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

## Keys

With Keys > ssh Agent ticked (`"agent": true` in `settings.json`), rosh is
an ssh agent for the programs in its tabs: `ssh`, `git` and `wosh` there
sign with the keys rosh holds. Each tab gets `SSH_AUTH_SOCK` (a socket only
the user can reach; a named pipe on Windows, which OpenSSH for Windows
understands). An agent that was running before is not asked any more in
the tabs. The keys are gone when rosh quits.

The menu entry switches the agent at once and writes the setting. A tab
that was open before the agent was first switched on does not know of it:
open a new one.

* **Key files.** Every private key in `~/.ssh` is the agent's, also one
  that is made while rosh runs. `agent_keys` in `settings.json` names the
  files instead, if only some are wanted or they are elsewhere. Keys in
  the OpenSSH format are understood (`ssh-keygen -p -f FILE` rewrites an
  older one). The passphrase of an encrypted one is asked for in the window when ssh
  first wants a signature with it, not when rosh starts. Keys > Unlock Keys
  asks at once, and Keys > Lock Keys forgets the opened keys and every
  passphrase and PIN.
* **YubiKey.** Keys > Use YubiKey (`"agent_yubikey": true`) adds the key in slot 9a of the PIV
  applet (`ykman piv keys generate 9a ...` makes one). The key stays in the
  YubiKey; rosh asks for the PIN, and the YubiKey for a touch if the key
  wants one. P-256, P-384 and RSA 2048. On Linux this needs `pcscd`.
* **Secure Enclave** (macOS). Keys > Create Secure Enclave Key makes a
  P-256 key that cannot leave the Mac and puts its public half on the
  clipboard. Every signature asks for Touch ID or the password. Keys >
  Delete Secure Enclave Key destroys it.
* **Touch ID for passphrases** (macOS). Keys > Save Passphrases with
  Touch ID asks for the passphrase of each key file once and stores it
  encrypted by a key of the Secure Enclave. From then on Touch ID opens the
  key file. Keys > Forget Saved Passphrases removes them.

Keys > Copy Public Keys puts every key's line for `authorized_keys` on the
clipboard. The agent only lists keys and signs: `ssh-add` cannot add to it.
Keys of FIDO2 authenticators (`sk-...`) and certificates are not supported.
What the Secure Enclave needs is kept in `keys` next to `settings.json`.

Step by step, in [`docs`](docs/README.md):
[a YubiKey for ssh](docs/yubikey.md) (PIN, PUK, making the key) and
[telling ssh about a key](docs/ssh-config.md) (`~/.ssh/config`, and what
to look at when ssh does not use the agent). Messages of rosh that have a
command in them open these pages with "Open Guide".

## Menus

File, Edit, View and Keys: in the bar at the top of the window on Windows and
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
  "agent": true,
  "agent_keys": [],
  "agent_yubikey": false,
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
  in `.github/workflows/ci.yml`. `libpcsclite` is for the YubiKey, to build
  and to run; `cargo build --release --no-default-features` leaves the
  YubiKey out and does not need it.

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
