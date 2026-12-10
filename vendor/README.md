# vendor

## gpui-terminal

A copy of [gpui-terminal](https://github.com/zortax/gpui-terminal) 0.1.0
(MIT OR Apache-2.0), with these changes:

* The terminal's replies to queries from the program (cursor position
  report, device attributes, ...) are written to the PTY. Upstream drops
  them. ConPTY asks for the cursor position at startup and shows nothing
  until it gets an answer, so on Windows no shell ever appeared.
* Mouse wheel scrolling through the history. Upstream has it as a stub and
  always paints the live screen.
* A compact scrollback (`src/archive.rs`, `src/scrollback.rs`). The grid
  keeps only the 500 most recent history lines; older ones are moved to an
  archive that stores text and style runs instead of 24 bytes a cell. The
  view keeps the scroll position itself and paints from archive or grid.
  `TerminalConfig::scrollback` is the number of lines to keep; upstream
  ignores it. `tests/capture_trim.rs` pins down the behaviour of
  `alacritty_terminal` that moving lines out of the grid relies on.
* A minimap on the right edge (`src/scrollbar.rs`): a small picture of the
  scrollback with a slider that can be dragged, as in VS Code.
* Text effects (`src/fx.rs`): characters typed on the cursor's line flicker
  in, deleted ones dissolve. `TerminalConfig::effects` turns them off.
* Selecting text with the mouse, copy and paste (`src/selection.rs`), with
  the rules of wash's browser terminal: drag, double click for a word,
  triple click for a line; the selection is copied when the button is
  released; Ctrl+Shift+C copies, Ctrl+C copies when something is selected,
  Ctrl+V, Ctrl+Shift+V and the right mouse button paste, Cmd+C and Cmd+V
  on a Mac. A program that
  tracks the mouse gets left clicks instead, unless Shift is held. Upstream
  has all of this as stubs.
* Mouse movement is reported to a program that asks for it (modes 1002 and
  1003), and text a program puts on the clipboard with OSC 52 goes to the
  system clipboard when no callback is set. A program that selects text
  itself (tmux, herdr, vim) needs both.
* Pictures, with the kitty graphics protocol (`src/graphics.rs`). The
  commands are taken out of the output before alacritty's parser, which
  drops them, and the cells a picture covers are marked so that it moves
  with them. The terminal also answers `CSI 14 t` (the size of the text
  area in pixels), and the resize callback gets that size for the PTY.
* Shift+Enter and Ctrl+Enter send a line feed (what Ctrl+J sends) and
  Alt+Enter sends ESC and Enter. Upstream sends a plain Enter for all, so
  a program could not tell them apart (a new line in Claude Code).
* The character under the block cursor is drawn in the background colour
  instead of being hidden.

## xattr

A copy of [xattr](https://github.com/Stebalien/xattr) 0.2.3
(MIT OR Apache-2.0), with one change: on Linux and Android `ENOATTR` is
taken from `libc::ENODATA`. libc 0.2.190 removed `libc::ENOATTR` there, and
the crate no longer compiles. gpui needs this version (through
`zed-async-tar`, which asks for xattr 0.2), so `Cargo.toml` patches it in.
