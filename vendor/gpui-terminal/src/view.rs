//! Main terminal view component for GPUI.
//!
//! This module provides [`TerminalView`], the primary component for embedding terminals
//! in GPUI applications. It manages:
//!
//! - **I/O Streams**: Accepts arbitrary [`Read`]/[`Write`]
//!   streams, allowing integration with any PTY implementation
//! - **Event Handling**: Keyboard and mouse input, with configurable callbacks
//! - **Rendering**: Efficient canvas-based rendering via [`TerminalRenderer`]
//! - **Configuration**: Font, colors, dimensions, and padding via [`TerminalConfig`]
//!
//! # Architecture
//!
//! The terminal uses a push-based async I/O architecture:
//!
//! 1. A background thread reads bytes from the PTY stdout in 4KB chunks
//! 2. Bytes are sent through a [flume](https://docs.rs/flume) channel to an async task
//! 3. The async task processes bytes through the VTE parser and calls `cx.notify()`
//! 4. GPUI repaints the terminal with the updated grid
//!
//! This approach ensures the terminal only wakes when data arrives, avoiding polling.
//!
//! # Thread Safety
//!
//! - [`TerminalView`] itself is not `Send` (it contains GPUI handles)
//! - The stdin writer is wrapped in `Arc<parking_lot::Mutex<>>` for thread-safe writes
//! - Callbacks ([`ResizeCallback`], [`KeyHandler`]) must be `Send + Sync`
//!
//! # Example
//!
//! ```ignore
//! use gpui::{Context, Edges, px};
//! use gpui_terminal::{ColorPalette, TerminalConfig, TerminalView};
//!
//! // In a GPUI window context:
//! let terminal = cx.new(|cx| {
//!     TerminalView::new(pty_writer, pty_reader, TerminalConfig::default(), cx)
//!         .with_resize_callback(move |cols, rows, _pixel_width, _pixel_height| {
//!             // Notify PTY of new dimensions
//!         })
//!         .with_exit_callback(|_, cx| {
//!             cx.quit();
//!         })
//! });
//!
//! // Focus the terminal to receive keyboard input
//! terminal.read(cx).focus_handle().focus(window);
//! ```

use crate::colors::ColorPalette;
use crate::event::{GpuiEventProxy, SharedWindowSize, TerminalEvent};
use crate::input::keystroke_to_bytes;
use crate::archive::Archive;
use crate::fx::{Effects, LineSnapshot};
use crate::graphics::{Graphics, Piece, Scanner};
use crate::scrollback::{self, Rows};
use crate::selection::{self, Pos, Selection};
use crate::render::TerminalRenderer;
use crate::scrollbar;
use crate::terminal::TerminalState;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::index::{Column, Line, Point as AlacPoint};
use gpui::{Edges, *};
use std::io::{Read, Write};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

/// Configuration for terminal creation and runtime updates.
///
/// This struct defines the terminal's appearance and behavior, including
/// grid dimensions, font settings, scrollback buffer, and color scheme.
///
/// # Default Values
///
/// | Field | Default |
/// |-------|---------|
/// | `cols` | 80 |
/// | `rows` | 24 |
/// | `font_family` | "monospace" |
/// | `font_size` | 14px |
/// | `scrollback` | 10000 |
/// | `line_height_multiplier` | 1.2 |
/// | `padding` | 0px all sides |
/// | `colors` | Default palette |
///
/// # Example
///
/// ```ignore
/// use gpui::{Edges, px};
/// use gpui_terminal::{ColorPalette, TerminalConfig};
///
/// let config = TerminalConfig {
///     cols: 120,
///     rows: 40,
///     font_family: "JetBrains Mono".into(),
///     font_size: px(13.0),
///     scrollback: 50000,
///     line_height_multiplier: 1.1,
///     padding: Edges::all(px(10.0)),
///     colors: ColorPalette::builder()
///         .background(0x1a, 0x1a, 0x1a)
///         .foreground(0xe0, 0xe0, 0xe0)
///         .build(),
/// };
/// ```
///
/// # Runtime Updates
///
/// Configuration can be updated at runtime via [`TerminalView::update_config`].
/// This is useful for implementing features like dynamic font sizing:
///
/// ```ignore
/// terminal.update(cx, |terminal, cx| {
///     let mut config = terminal.config().clone();
///     config.font_size += px(1.0);
///     terminal.update_config(config, cx);
/// });
/// ```
#[derive(Clone, Debug)]
pub struct TerminalConfig {
    /// Number of columns (character width) in the terminal
    pub cols: usize,

    /// Number of rows (lines) in the terminal
    pub rows: usize,

    /// Font family name (e.g., "Fira Code", "JetBrains Mono")
    pub font_family: String,

    /// Font size in pixels
    pub font_size: Pixels,

    /// Maximum number of scrollback lines to keep in history
    pub scrollback: usize,

    /// Multiplier for line height to accommodate tall glyphs (e.g., nerd fonts)
    /// Default is 1.2 (20% extra height)
    pub line_height_multiplier: f32,

    /// Padding around the terminal content (top, right, bottom, left)
    /// The padding area renders with the terminal's background color
    pub padding: Edges<Pixels>,

    /// Color palette for terminal colors (16 ANSI colors, 256 extended colors,
    /// foreground, background, and cursor colors)
    pub colors: ColorPalette,

    /// Animate characters as they are typed and deleted (see [`crate::fx`]).
    pub effects: bool,

    /// Show a small picture of the scrollback on the right edge. Without
    /// it there is a plain scrollbar that takes no room.
    pub minimap: bool,

    /// Copy the selection to the clipboard when the mouse button is
    /// released.
    pub copy_on_select: bool,

    /// The right mouse button pastes.
    pub right_click_paste: bool,

    /// Ctrl+C copies when something is selected, and Ctrl+V pastes.
    /// (Ctrl+Shift+C and Ctrl+Shift+V always copy and paste, and so do
    /// Cmd+C and Cmd+V on a Mac.)
    pub ctrl_copy_paste: bool,

    /// A size for the terminal that the window does not decide. While it
    /// holds a size, the terminal has that many columns and rows whatever
    /// the window's size (what does not fit is cut off). The player of a
    /// recording uses it: a recording has to be shown at the size it was
    /// made at.
    pub size_lock: Option<SizeLock>,
}

/// See [`TerminalConfig::size_lock`]: columns and rows.
pub type SizeLock = Arc<parking_lot::Mutex<Option<(usize, usize)>>>;

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            font_family: "monospace".into(),
            font_size: px(14.0),
            scrollback: 10000,
            line_height_multiplier: 1.2,
            padding: Edges::all(px(0.0)),
            colors: ColorPalette::default(),
            effects: true,
            minimap: true,
            copy_on_select: true,
            right_click_paste: true,
            ctrl_copy_paste: true,
            size_lock: None,
        }
    }
}

/// Callback type for PTY resize notifications.
///
/// This callback is invoked when the terminal grid dimensions change,
/// typically due to window resizing. The callback receives the new
/// column and row counts.
///
/// # Arguments
///
/// * `cols` - New number of columns (characters wide)
/// * `rows` - New number of rows (lines tall)
///
/// # Thread Safety
///
/// This callback must be `Send + Sync` as it may be called from the render thread.
///
/// # Example
///
/// ```ignore
/// use portable_pty::PtySize;
///
/// let pty = Arc::new(Mutex::new(pty_master));
/// let pty_clone = pty.clone();
///
/// terminal.with_resize_callback(move |cols, rows, pixel_width, pixel_height| {
///     pty_clone.lock().resize(PtySize {
///         cols: cols as u16,
///         rows: rows as u16,
///         pixel_width,
///         pixel_height,
///     }).ok();
/// });
/// ```
///
/// The last two arguments are the size of the text area in device pixels.
/// Programs that show pictures read it from the PTY to know how many
/// pixels a cell has.
pub type ResizeCallback = Box<dyn Fn(usize, usize, u16, u16) + Send + Sync>;

/// Callback type for key event interception.
///
/// This callback is invoked before the terminal processes a key event,
/// allowing you to intercept and handle specific key combinations.
///
/// # Arguments
///
/// * `event` - The key down event from GPUI
///
/// # Returns
///
/// * `true` - Consume the event (terminal will not process it)
/// * `false` - Let the terminal handle the event normally
///
/// # Thread Safety
///
/// This callback must be `Send + Sync`.
///
/// # Example
///
/// ```ignore
/// terminal.with_key_handler(|event| {
///     let keystroke = &event.keystroke;
///
///     // Intercept Ctrl++ for font size increase
///     if keystroke.modifiers.control && (keystroke.key == "+" || keystroke.key == "=") {
///         // Handle font size increase
///         return true; // Consume the event
///     }
///
///     // Intercept Ctrl+- for font size decrease
///     if keystroke.modifiers.control && keystroke.key == "-" {
///         // Handle font size decrease
///         return true;
///     }
///
///     false // Let terminal handle all other keys
/// });
/// ```
pub type KeyHandler = Box<dyn Fn(&KeyDownEvent) -> bool + Send + Sync>;

/// Callback for terminal bell events.
///
/// This callback is invoked when the terminal bell is triggered (BEL character,
/// ASCII 0x07), allowing you to play a sound or show a visual indicator.
///
/// # Arguments
///
/// * `window` - The GPUI window
/// * `cx` - The context for the TerminalView
///
/// # Example
///
/// ```ignore
/// terminal.with_bell_callback(|window, cx| {
///     // Option 1: Visual bell (flash the window or show an indicator)
///     // Option 2: Play a sound
///     // Option 3: Notify the user via system notification
/// });
/// ```
pub type BellCallback = Box<dyn Fn(&mut Window, &mut Context<TerminalView>)>;

/// Callback for terminal title changes.
///
/// This callback is invoked when the terminal title changes via escape sequences
/// (OSC 0, OSC 2), allowing you to update the window or tab title.
///
/// # Arguments
///
/// * `window` - The GPUI window
/// * `cx` - The context for the TerminalView
/// * `title` - The new title string
///
/// # Example
///
/// ```ignore
/// terminal.with_title_callback(|window, cx, title| {
///     // Update the window title
///     // Or update a tab label in a tabbed interface
///     println!("Terminal title changed to: {}", title);
/// });
/// ```
pub type TitleCallback = Box<dyn Fn(&mut Window, &mut Context<TerminalView>, &str)>;

/// Callback for clipboard store requests.
///
/// This callback is invoked when the terminal wants to store data to the clipboard
/// via OSC 52 escape sequence. Applications like tmux and vim can use this to
/// copy text to the system clipboard.
///
/// # Arguments
///
/// * `window` - The GPUI window
/// * `cx` - The context for the TerminalView
/// * `text` - The text to store in the clipboard
///
/// # Example
///
/// ```ignore
/// use gpui_terminal::Clipboard;
///
/// terminal.with_clipboard_store_callback(|window, cx, text| {
///     if let Ok(mut clipboard) = Clipboard::new() {
///         clipboard.copy(text).ok();
///     }
/// });
/// ```
pub type ClipboardStoreCallback = Box<dyn Fn(&mut Window, &mut Context<TerminalView>, &str)>;

/// Callback for terminal exit events.
///
/// This callback is invoked when the terminal process exits (e.g., shell exits,
/// process terminates). This is detected when the PTY reader reaches EOF.
///
/// # Arguments
///
/// * `window` - The GPUI window
/// * `cx` - The context for the TerminalView
///
/// # Example
///
/// ```ignore
/// terminal.with_exit_callback(|window, cx| {
///     // Option 1: Quit the application
///     cx.quit();
///
///     // Option 2: Close this terminal tab/pane
///     // terminal_manager.close_terminal(terminal_id);
///
///     // Option 3: Show an exit message
///     // show_notification("Terminal exited");
/// });
/// ```
pub type ExitCallback = Box<dyn Fn(&mut Window, &mut Context<TerminalView>)>;

/// The main terminal view component for GPUI applications.
///
/// `TerminalView` is a GPUI entity that implements the [`Render`] trait,
/// providing a complete terminal emulator that can be embedded in any GPUI application.
///
/// # Responsibilities
///
/// - **Terminal State**: Manages the grid, cursor, and colors via [`TerminalState`]
/// - **I/O Streams**: Reads from PTY stdout and writes to PTY stdin
/// - **Event Handling**: Processes keyboard, mouse, and resize events
/// - **Rendering**: Paints text, backgrounds, and cursor via [`TerminalRenderer`]
/// - **Callbacks**: Dispatches events to user-provided callbacks
///
/// # Creating a Terminal
///
/// Use [`TerminalView::new`] within a GPUI entity context:
///
/// ```ignore
/// let terminal = cx.new(|cx| {
///     TerminalView::new(writer, reader, config, cx)
///         .with_resize_callback(resize_callback)
///         .with_exit_callback(|_, cx| cx.quit())
/// });
/// ```
///
/// # Focus
///
/// The terminal must be focused to receive keyboard input:
///
/// ```ignore
/// terminal.read(cx).focus_handle().focus(window);
/// ```
///
/// # Callbacks
///
/// Configure behavior through builder methods:
///
/// - [`with_resize_callback`](Self::with_resize_callback) - PTY size changes
/// - [`with_exit_callback`](Self::with_exit_callback) - Process exit
/// - [`with_key_handler`](Self::with_key_handler) - Key event interception
/// - [`with_bell_callback`](Self::with_bell_callback) - Terminal bell
/// - [`with_title_callback`](Self::with_title_callback) - Title changes
/// - [`with_clipboard_store_callback`](Self::with_clipboard_store_callback) - Clipboard writes
///
/// # Thread Safety
///
/// `TerminalView` is not `Send` as it contains GPUI handles. The stdin writer
/// is internally wrapped in `Arc<parking_lot::Mutex<>>` for safe concurrent access.
pub struct TerminalView {
    /// The terminal state managing the grid and VTE parser
    state: TerminalState,

    /// The renderer for drawing terminal content
    renderer: TerminalRenderer,

    /// Focus handle for keyboard event handling
    focus_handle: FocusHandle,

    /// Writer for sending input to the terminal process
    stdin_writer: Arc<parking_lot::Mutex<Box<dyn Write + Send>>>,

    /// Receiver for terminal events from the event proxy
    event_rx: mpsc::Receiver<TerminalEvent>,

    /// Configuration used to create this terminal
    config: TerminalConfig,

    /// Async task that reads bytes and notifies the view (push-based)
    #[allow(dead_code)]
    _reader_task: Task<()>,

    /// Where the terminal was last painted, and with what cell size. The
    /// mouse handlers need it to turn window coordinates into cells and
    /// scrollbar positions.
    layout: Rc<Cell<Option<Layout>>>,

    /// Wheel movement that did not yet add up to a whole line. Trackpads
    /// report a few pixels at a time.
    scroll_remainder: f32,

    /// Set while the scrollbar thumb is dragged: the distance from the top
    /// of the thumb to the point where it was grabbed.
    scrollbar_grab: Option<f32>,

    /// The mouse is over the scrollbar strip.
    scrollbar_hovered: bool,

    /// Running text effects (see [`crate::fx`]).
    effects: Effects,

    /// Old scrollback lines, moved out of the terminal's grid (see
    /// [`crate::scrollback`]). Shared with the paint closure.
    archive: Rc<RefCell<Archive>>,

    /// How far the view is scrolled: rows up from the bottom. The grid's
    /// own scroll position is not used; it cannot reach into the archive.
    scroll_offset: usize,

    /// Text selected with the mouse (see [`crate::selection`]).
    selection: Option<Selection>,

    /// The pictures (see [`crate::graphics`]). Shared with the paint
    /// closure.
    graphics: Rc<RefCell<Graphics>>,

    /// Takes the commands for pictures out of the program's output.
    scanner: Scanner,

    /// The size that programs are told when they ask for the size of the
    /// text area in pixels. The event proxy has the other end.
    reported_size: SharedWindowSize,

    /// The left button went down while the program was tracking the mouse:
    /// its release is the program's too.
    mouse_reported: bool,

    /// The same for the right button.
    right_reported: bool,

    /// The cell of the last mouse report, so that a movement inside a cell
    /// is not reported again.
    reported_cell: Option<AlacPoint>,

    /// Callback to notify the PTY about size changes
    resize_callback: Option<Arc<ResizeCallback>>,

    /// Optional callback to intercept key events before terminal processing
    key_handler: Option<Arc<KeyHandler>>,

    /// Callback for terminal bell events
    bell_callback: Option<BellCallback>,

    /// Callback for terminal title changes
    title_callback: Option<TitleCallback>,

    /// Callback for clipboard store requests
    clipboard_store_callback: Option<ClipboardStoreCallback>,

    /// Callback for terminal exit events
    exit_callback: Option<ExitCallback>,
}

/// The geometry of the last paint.
#[derive(Clone, Copy)]
struct Layout {
    bounds: Bounds<Pixels>,
    padding: Edges<Pixels>,
    cell_width: Pixels,
    cell_height: Pixels,
    /// Width of the minimap, or of the plain scrollbar, on the right edge.
    minimap_width: Pixels,
    /// Device pixels in one of the window's pixels.
    scale: f32,
}

impl Layout {
    /// The strip on the right edge where the scrollbar lives.
    fn scrollbar_strip(&self) -> Bounds<Pixels> {
        let width = self.minimap_width.min(self.bounds.size.width);
        Bounds {
            origin: point(self.bounds.right() - width, self.bounds.top()),
            size: size(width, self.bounds.size.height),
        }
    }

    /// The cell under a window position, clamped to the grid.
    fn cell_at(&self, position: Point<Pixels>, cols: usize, rows: usize) -> AlacPoint {
        let x: f32 = ((position.x - self.bounds.left() - self.padding.left) / self.cell_width).into();
        let y: f32 = ((position.y - self.bounds.top() - self.padding.top) / self.cell_height).into();
        let col = (x.max(0.0) as usize).min(cols.saturating_sub(1));
        let row = (y.max(0.0) as usize).min(rows.saturating_sub(1));
        AlacPoint::new(Line(row as i32), Column(col))
    }

    /// Where a window position is in the text, for selecting: the row of
    /// the view (which may be above or below it), the cell, and the
    /// boundary between cells that is nearest.
    fn text_position(&self, position: Point<Pixels>, cols: usize) -> (i32, usize, usize) {
        let x: f32 = ((position.x - self.bounds.left() - self.padding.left) / self.cell_width).into();
        let y: f32 = ((position.y - self.bounds.top() - self.padding.top) / self.cell_height).into();
        let cell = (x.max(0.0) as usize).min(cols.saturating_sub(1));
        let boundary = ((x + 0.5).max(0.0) as usize).min(cols);
        (y.floor() as i32, cell, boundary)
    }
}

impl TerminalView {
    /// Create a new terminal with provided I/O streams.
    ///
    /// This method initializes a new terminal emulator with the given stdin writer
    /// and stdout reader. It spawns a background task to read from stdout and
    /// process incoming bytes through the VTE parser.
    ///
    /// # Arguments
    ///
    /// * `stdin_writer` - Writer for sending input bytes to the terminal process
    /// * `stdout_reader` - Reader for receiving output bytes from the terminal process
    /// * `config` - Terminal configuration (dimensions, font, etc.)
    /// * `cx` - GPUI context for this view
    ///
    /// # Returns
    ///
    /// A new `TerminalView` instance ready to be rendered.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // In a GPUI window context:
    /// let terminal = cx.new(|cx| {
    ///     TerminalView::new(stdin_writer, stdout_reader, TerminalConfig::default(), cx)
    /// });
    /// ```
    pub fn new<W, R>(
        stdin_writer: W,
        stdout_reader: R,
        config: TerminalConfig,
        cx: &mut Context<Self>,
    ) -> Self
    where
        W: Write + Send + 'static,
        R: Read + Send + 'static,
    {
        // Create event channel for terminal events
        let (event_tx, event_rx) = mpsc::channel();

        // Clone event_tx for the reader task to send Exit event when PTY closes
        let exit_event_tx = event_tx.clone();

        // Wrap stdin writer in Arc<Mutex> for thread-safe access
        let stdin_writer = Arc::new(parking_lot::Mutex::new(
            Box::new(stdin_writer) as Box<dyn Write + Send>
        ));

        // Create event proxy for alacritty. It shares the writer so that the
        // terminal can answer queries from the program.
        let event_proxy = GpuiEventProxy::new(event_tx).with_writer(stdin_writer.clone());
        let reported_size = event_proxy.size();

        // Create terminal state
        let state = TerminalState::new(config.cols, config.rows, event_proxy);

        // Create renderer with font settings and color palette
        let renderer = TerminalRenderer::new(
            config.font_family.clone(),
            config.font_size,
            config.line_height_multiplier,
            config.colors.clone(),
        );

        // Create focus handle
        let focus_handle = cx.focus_handle();


        // Create async channel for bytes (push-based notification)
        // Using flume instead of smol::channel because flume is executor-agnostic
        // and properly wakes GPUI's async executor when data arrives
        let (bytes_tx, bytes_rx) = flume::unbounded::<Vec<u8>>();

        // Spawn background thread to read from stdout
        // This thread sends bytes through the async channel
        thread::spawn(move || {
            Self::read_stdout_blocking(stdout_reader, bytes_tx);
        });

        // Spawn async task that awaits on the channel and notifies the view
        // This is push-based: the task blocks until bytes arrive, then immediately notifies
        let reader_task = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                // Wait for bytes from the background reader (blocks until data arrives)
                match bytes_rx.recv_async().await {
                    Ok(bytes) => {
                        // Process bytes and notify the view
                        let result = this.update(cx, |view: &mut Self, cx: &mut Context<Self>| {
                            let before = view.cursor_line();
                            view.feed(&bytes);
                            let after = view.cursor_line();
                            view.effects.observe(&before, &after, bytes.len(), Instant::now());
                            cx.notify();
                        });
                        if result.is_err() {
                            // View was dropped, exit
                            break;
                        }
                    }
                    Err(_) => {
                        // Channel closed - PTY has finished, send Exit event
                        let _ = exit_event_tx.send(TerminalEvent::Exit);
                        // Notify view to process the Exit event
                        let _ = this.update(cx, |_view, cx: &mut Context<Self>| {
                            cx.notify();
                        });
                        break;
                    }
                }
            }
        });

        Self {
            state,
            renderer,
            focus_handle,
            stdin_writer,
            event_rx,
            effects: Effects::new(config.effects),
            archive: Rc::new(RefCell::new(Archive::new(config.cols, config.scrollback))),
            scroll_offset: 0,
            selection: None,
            graphics: Rc::new(RefCell::new(Graphics::new())),
            scanner: Scanner::default(),
            reported_size,
            mouse_reported: false,
            right_reported: false,
            reported_cell: None,
            config,
            _reader_task: reader_task,
            layout: Rc::new(Cell::new(None)),
            scroll_remainder: 0.0,
            scrollbar_grab: None,
            scrollbar_hovered: false,
            resize_callback: None,
            key_handler: None,
            bell_callback: None,
            title_callback: None,
            clipboard_store_callback: None,
            exit_callback: None,
        }
    }

    /// Set a callback to be invoked when the terminal is resized.
    ///
    /// This callback should resize the underlying PTY to match the new dimensions.
    /// The callback receives (cols, rows) as arguments.
    ///
    /// # Arguments
    ///
    /// * `callback` - A function that will be called with (cols, rows) on resize
    pub fn with_resize_callback(
        mut self,
        callback: impl Fn(usize, usize, u16, u16) + Send + Sync + 'static,
    ) -> Self {
        self.resize_callback = Some(Arc::new(Box::new(callback)));
        self
    }

    /// Set a callback to intercept key events before terminal processing.
    ///
    /// The callback receives the key event and should return `true` to consume
    /// the event (prevent the terminal from processing it), or `false` to allow
    /// normal terminal processing.
    ///
    /// # Arguments
    ///
    /// * `handler` - A function that receives key events and returns whether to consume them
    ///
    /// # Example
    ///
    /// ```ignore
    /// terminal.with_key_handler(|event| {
    ///     // Handle Ctrl++ to increase font size
    ///     if event.keystroke.modifiers.control && event.keystroke.key == "+" {
    ///         // Handle the event
    ///         return true; // Consume the event
    ///     }
    ///     false // Let terminal handle it
    /// })
    /// ```
    pub fn with_key_handler(
        mut self,
        handler: impl Fn(&KeyDownEvent) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.key_handler = Some(Arc::new(Box::new(handler)));
        self
    }

    /// Set a callback to be invoked when the terminal bell is triggered.
    ///
    /// The callback receives a mutable reference to the window and context,
    /// allowing you to play a sound or show a visual indicator.
    ///
    /// # Arguments
    ///
    /// * `callback` - A function that will be called when the bell is triggered
    ///
    /// # Example
    ///
    /// ```ignore
    /// terminal.with_bell_callback(|window, cx| {
    ///     // Play a sound or flash the screen
    /// })
    /// ```
    pub fn with_bell_callback(
        mut self,
        callback: impl Fn(&mut Window, &mut Context<TerminalView>) + 'static,
    ) -> Self {
        self.bell_callback = Some(Box::new(callback));
        self
    }

    /// Set a callback to be invoked when the terminal title changes.
    ///
    /// The callback receives a mutable reference to the window and context,
    /// along with the new title string.
    ///
    /// # Arguments
    ///
    /// * `callback` - A function that will be called with the new title
    ///
    /// # Example
    ///
    /// ```ignore
    /// terminal.with_title_callback(|window, cx, title| {
    ///     // Update window title or tab title
    /// })
    /// ```
    pub fn with_title_callback(
        mut self,
        callback: impl Fn(&mut Window, &mut Context<TerminalView>, &str) + 'static,
    ) -> Self {
        self.title_callback = Some(Box::new(callback));
        self
    }

    /// Set a callback to be invoked when the terminal wants to store data to the clipboard.
    ///
    /// The callback receives a mutable reference to the window and context,
    /// along with the text to store. This is typically triggered by OSC 52 escape sequences.
    ///
    /// # Arguments
    ///
    /// * `callback` - A function that will be called with the text to store
    ///
    /// # Example
    ///
    /// ```ignore
    /// terminal.with_clipboard_store_callback(|window, cx, text| {
    ///     // Store text to system clipboard
    /// })
    /// ```
    pub fn with_clipboard_store_callback(
        mut self,
        callback: impl Fn(&mut Window, &mut Context<TerminalView>, &str) + 'static,
    ) -> Self {
        self.clipboard_store_callback = Some(Box::new(callback));
        self
    }

    /// Set a callback to be invoked when the terminal process exits.
    ///
    /// The callback receives a mutable reference to the window and context,
    /// allowing you to close the terminal view or show an exit message.
    ///
    /// # Arguments
    ///
    /// * `callback` - A function that will be called when the process exits
    ///
    /// # Example
    ///
    /// ```ignore
    /// terminal.with_exit_callback(|window, cx| {
    ///     // Close the terminal tab or show exit message
    /// })
    /// ```
    pub fn with_exit_callback(
        mut self,
        callback: impl Fn(&mut Window, &mut Context<TerminalView>) + 'static,
    ) -> Self {
        self.exit_callback = Some(Box::new(callback));
        self
    }

    /// Background thread that reads from stdout.
    ///
    /// This function runs in a background thread, continuously reading bytes
    /// from the stdout reader and sending them through the async channel.
    /// The async channel allows the main async task to be woken up immediately
    /// when data arrives (push-based).
    fn read_stdout_blocking<R: Read + Send + 'static>(
        mut stdout_reader: R,
        bytes_tx: flume::Sender<Vec<u8>>,
    ) {
        let mut buffer = [0u8; 4096];

        loop {
            match stdout_reader.read(&mut buffer) {
                Ok(0) => {
                    // EOF - channel will be dropped, signaling completion
                    break;
                }
                Ok(n) => {
                    // Send bytes to the async task
                    let bytes = buffer[..n].to_vec();
                    if bytes_tx.send(bytes).is_err() {
                        break; // Channel closed
                    }
                }
                Err(_) => {
                    // Read error
                    break;
                }
            }
        }
    }

    /// Handle keyboard input events.
    ///
    /// Converts GPUI keystrokes to terminal escape sequences and writes them
    /// to the stdin writer. If a key handler is set and returns true, the event
    /// is consumed and not sent to the terminal.
    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // Check if key handler wants to consume this event
        if let Some(ref handler) = self.key_handler
            && handler(event)
        {
            return; // Event consumed by handler
        }

        // Copy and paste, as in wash: Ctrl+Shift+C copies; Ctrl+C copies when
        // something is selected and is ^C otherwise; Ctrl+V and Ctrl+Shift+V
        // paste (the literal-next ^V is lost); Cmd+C and Cmd+V on a Mac.
        let keys = &event.keystroke;
        let (ctrl, shift, cmd) = (keys.modifiers.control, keys.modifiers.shift, keys.modifiers.platform);
        if !keys.modifiers.alt && (ctrl != cmd) && (!cmd || cfg!(target_os = "macos")) {
            match keys.key.to_ascii_lowercase().as_str() {
                "c" if cmd || shift => {
                    self.copy_selection(cx);
                    return;
                }
                "c" if self.config.ctrl_copy_paste && self.selection_range().is_some() => {
                    self.copy_selection(cx);
                    self.clear_selection(cx);
                    return;
                }
                "v" if cmd || shift || self.config.ctrl_copy_paste => {
                    self.paste(cx);
                    return;
                }
                _ => {}
            }
        }

        if let Some(bytes) = keystroke_to_bytes(&event.keystroke, self.state.mode()) {
            // Typing brings the view back to the live screen.
            if self.scroll_offset != 0 {
                self.scroll_offset = 0;
                cx.notify();
            }
            self.clear_selection(cx);
            let mut writer = self.stdin_writer.lock();
            let _ = writer.write_all(&bytes);
            let _ = writer.flush();
        }
    }

    /// Columns of the terminal.
    fn columns(&self) -> usize {
        self.state.with_term(|term| term.columns())
    }

    /// Row `row` of the scrollback for [`crate::selection`]: a character
    /// for each cell, and whether the terminal wrapped the row.
    fn row_chars(&self, row: usize) -> (Vec<char>, bool) {
        let archive = self.archive.borrow();
        self.state.with_term(|term| {
            let rows = Rows::new(&archive, term);
            let mut cells = Vec::new();
            rows.read(row, &mut cells);
            let spacer = |flags: Flags| flags.contains(Flags::WIDE_CHAR_SPACER);
            // The cells of a picture hold markers, not text.
            let picture = |cell: &alacritty_terminal::term::cell::Cell| crate::graphics::marker_of(cell).is_some();
            let chars = cells.iter().map(|cell| match cell {
                cell if spacer(cell.flags) => selection::SPACER,
                cell if picture(cell) => ' ',
                cell => cell.c,
            });
            (chars.collect(), rows.wraps(row))
        })
    }

    /// The range of text that is selected, if any.
    fn selection_range(&self) -> Option<selection::Range> {
        self.selection?.range(self.columns(), |row| self.row_chars(row).0)
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.selection.take().is_some() {
            cx.notify();
        }
    }

    /// Puts the selected text on the clipboard.
    pub fn copy_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(range) = self.selection_range() {
            let text = selection::text(range, self.columns(), |row| self.row_chars(row));
            if !text.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
    }

    /// Columns and rows of the terminal as it is drawn now.
    pub fn grid_size(&self) -> (usize, usize) {
        self.state.with_term(|term| (term.columns(), term.screen_lines()))
    }

    /// Whether any text is selected.
    pub fn has_selection(&self) -> bool {
        self.selection_range().is_some()
    }

    /// The screen as escape sequences (see [`crate::snapshot`]): what a
    /// recording that starts now should begin with.
    pub fn screen_snapshot(&self) -> String {
        self.state.with_term(crate::snapshot::ansi_snapshot)
    }

    /// Sends the clipboard's text to the program.
    pub fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let bracketed = self.state.mode().contains(TermMode::BRACKETED_PASTE);
        let bytes = selection::encode_paste(&text, bracketed);
        self.scroll_offset = 0;
        self.clear_selection(cx);
        cx.notify();
        let mut writer = self.stdin_writer.lock();
        let _ = writer.write_all(bytes.as_bytes());
        let _ = writer.flush();
    }

    /// The place in the text under a window position, and the row of the
    /// view it is on (less than 0 or past the last row when the mouse is
    /// above or below the text).
    fn text_position(&self, position: Point<Pixels>) -> Option<(Pos, i32, usize)> {
        let layout = self.layout.get()?;
        let scroll = self.scroll_state();
        let (view_row, cell, col) = layout.text_position(position, self.columns());
        let on_screen = view_row.clamp(0, scroll.screen as i32 - 1) as usize;
        let row = scroll.history - scroll.offset + on_screen;
        Some((Pos { row, col, cell }, view_row, scroll.screen))
    }

    /// Tells a program that tracks the mouse about a button.
    /// Returns whether it was told.
    fn report_button(
        &mut self,
        button: MouseButton,
        position: Point<Pixels>,
        modifiers: &Modifiers,
        pressed: bool,
    ) -> bool {
        let Some(layout) = self.layout.get() else {
            return false;
        };
        let (cols, rows) = self.state.with_term(|term| (term.columns(), term.screen_lines()));
        let cell = layout.cell_at(position, cols, rows);
        let modifiers = crate::mouse::encode_modifiers(modifiers.shift, modifiers.alt, modifiers.control);
        let report = crate::mouse::mouse_button_report(button, pressed, cell, modifiers, self.state.mode());
        let Some(bytes) = report else {
            return false;
        };
        self.reported_cell = Some(cell);
        let mut writer = self.stdin_writer.lock();
        let _ = writer.write_all(&bytes);
        let _ = writer.flush();
        true
    }

    /// Tells a program that tracks the mouse that it moved: while a button
    /// is held whose press the program got (a drag), or always when the
    /// program asked for every movement. Without this a program cannot
    /// select text itself.
    fn report_motion(&mut self, event: &MouseMoveEvent) {
        let mode = self.state.mode();
        if !mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
            return;
        }
        let button = match event.pressed_button {
            Some(MouseButton::Left) if self.mouse_reported => Some(MouseButton::Left),
            Some(MouseButton::Right) if self.right_reported => Some(MouseButton::Right),
            // A press the program did not get: rosh is selecting, or the
            // press was outside the terminal.
            Some(_) => return,
            None if event.modifiers.shift => return,
            None => None,
        };
        let Some(layout) = self.layout.get() else {
            return;
        };
        let (cols, rows) = self.state.with_term(|term| (term.columns(), term.screen_lines()));
        let cell = layout.cell_at(event.position, cols, rows);
        if self.reported_cell == Some(cell) {
            return;
        }
        let modifiers =
            crate::mouse::encode_modifiers(event.modifiers.shift, event.modifiers.alt, event.modifiers.control);
        let Some(bytes) = crate::mouse::mouse_motion_report(button, cell, modifiers, mode) else {
            return;
        };
        self.reported_cell = Some(cell);
        let mut writer = self.stdin_writer.lock();
        let _ = writer.write_all(&bytes);
        let _ = writer.flush();
    }

    /// The characters on the cursor's line, for the text effects.
    fn cursor_line(&self) -> LineSnapshot {
        if !self.effects.enabled() {
            return LineSnapshot { line: 0, chars: Vec::new() };
        }
        self.state.with_term(|term| {
            let grid = term.grid();
            let line = grid.cursor.point.line;
            LineSnapshot {
                line: line.0,
                chars: (0..grid.columns()).map(|col| grid[line][Column(col)].c).collect(),
            }
        })
    }

    /// Takes a chunk of the program's output: text and escape sequences
    /// for the terminal, and commands for pictures, which the terminal's
    /// parser does not know (see [`crate::graphics`]).
    fn feed(&mut self, bytes: &[u8]) {
        // What a cell measures, for pictures that come with a size in
        // pixels and for programs that ask.
        if let Some(layout) = self.layout.get() {
            let cell_width = f32::from(layout.cell_width) * layout.scale;
            let cell_height = f32::from(layout.cell_height) * layout.scale;
            self.graphics.borrow_mut().set_cell_size(cell_width, cell_height);
            let (cols, rows) = self.state.with_term(|term| (term.columns(), term.screen_lines()));
            *self.reported_size.lock() = alacritty_terminal::event::WindowSize {
                num_lines: rows as u16,
                num_cols: cols as u16,
                cell_width: cell_width as u16,
                cell_height: cell_height as u16,
            };
        }

        let mut pieces = Vec::new();
        self.scanner.feed(bytes, &mut pieces);
        for piece in pieces {
            // The scrollback is looked after piece by piece: a picture can
            // scroll the screen by many lines.
            let history_before = self.grid_history();
            match piece {
                Piece::Text(text) => self.state.process_bytes(text),
                Piece::Esc => self.state.process_bytes(b"\x1b"),
                Piece::Apc(sequence) => {
                    let reply = self.graphics.borrow_mut().handle(&sequence, &mut self.state);
                    if let Some(reply) = reply {
                        let mut writer = self.stdin_writer.lock();
                        let _ = writer.write_all(reply.as_bytes());
                        let _ = writer.flush();
                    }
                }
            }
            self.after_output(history_before);
        }
    }

    /// Lines of history in the terminal's grid, or `None` on the
    /// alternate screen, which has none.
    fn grid_history(&self) -> Option<usize> {
        self.state.with_term(|term| {
            (!term.mode().contains(TermMode::ALT_SCREEN)).then(|| term.grid().history_size())
        })
    }

    /// Looks after the scrollback when a chunk of output has been processed.
    /// `history_before` is [`Self::grid_history`] from before the chunk.
    fn after_output(&mut self, history_before: Option<usize>) {
        let (Some(before), Some(after)) = (history_before, self.grid_history()) else {
            return;
        };
        let mut archive = self.archive.borrow_mut();
        if after < before {
            // Output only ever adds history, so the program cleared it
            // (`clear`, `cls`, a reset). Our part of it goes too.
            archive.clear();
            self.scroll_offset = 0;
            // The rows the selection was on are gone.
            self.selection = None;
            return;
        }
        // A view that is scrolled up stays on the lines it shows.
        if self.scroll_offset != 0 {
            self.scroll_offset += after - before;
        }
        self.state.with_term_mut(|term| scrollback::archive_old_lines(term, &mut archive));
    }

    /// The scrollback position, as the scrollbar sees it.
    fn scroll_state(&self) -> scrollbar::Scroll {
        let archive = self.archive.borrow();
        self.state.with_term(|term| Rows::new(&archive, term).scroll(self.scroll_offset))
    }

    /// Scrolls so that the view is `offset` rows up from the bottom.
    fn scroll_to_offset(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = offset.min(self.scroll_state().history);
        if offset != self.scroll_offset {
            self.scroll_offset = offset;
            cx.notify();
        }
    }

    /// Moves the dragged scrollbar thumb so that the grabbed point is at
    /// window height `y`.
    fn drag_scrollbar(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let (Some(grab), Some(layout)) = (self.scrollbar_grab, self.layout.get()) else {
            return;
        };
        let strip = layout.scrollbar_strip();
        let top: f32 = (y - strip.top()).into();
        let scroll = self.scroll_state();
        let offset = scrollbar::offset_for_slider_top(scroll, strip.size.height.into(), top - grab);
        self.scroll_to_offset(offset, cx);
    }

    /// Handle mouse down events: focus, and the scrollbar.
    ///
    /// A press on the minimap's slider grabs it. A press elsewhere in the
    /// minimap moves the middle of the slider there and grabs it.
    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Request focus when clicking the terminal
        window.focus(&self.focus_handle);
        cx.notify();

        if let Some(layout) = self.layout.get() {
            let strip = layout.scrollbar_strip();
            let scroll = self.scroll_state();
            if strip.contains(&event.position) {
                let map = scrollbar::layout(scroll, strip.size.height.into());
                let (top, height) = (map.slider_top, map.slider_height);
                let y: f32 = (event.position.y - strip.top()).into();
                let on_slider = y >= top && y < top + height;
                self.scrollbar_grab = Some(if on_slider { y - top } else { height / 2.0 });
                self.drag_scrollbar(event.position.y, cx);
                return;
            }
        }

        // A program that tracks the mouse (vim, htop, ...) gets the click.
        // Holding Shift selects text all the same.
        if self.state.mode().intersects(TermMode::MOUSE_MODE) && !event.modifiers.shift {
            self.mouse_reported = self.report_button(MouseButton::Left, event.position, &event.modifiers, true);
            return;
        }

        if let Some((pos, _, _)) = self.text_position(event.position) {
            self.selection = Some(Selection::start(pos, event.click_count));
        }
    }

    /// Handle mouse up events: ends a scrollbar drag or a selection. What
    /// was selected goes to the clipboard at once, as in wash.
    fn on_mouse_up(&mut self, event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.scrollbar_grab.take().is_some() {
            cx.notify();
        }
        if std::mem::take(&mut self.mouse_reported) {
            self.report_button(MouseButton::Left, event.position, &event.modifiers, false);
        }
        self.finish_selection(cx);
    }

    /// The right button pastes. A program that tracks the mouse gets the
    /// click instead, unless Shift is held.
    fn on_right_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        if self.state.mode().intersects(TermMode::MOUSE_MODE) && !event.modifiers.shift {
            self.right_reported = self.report_button(MouseButton::Right, event.position, &event.modifiers, true);
            return;
        }
        if self.config.right_click_paste {
            self.paste(cx);
        }
    }

    fn on_right_mouse_up(&mut self, event: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        if std::mem::take(&mut self.right_reported) {
            self.report_button(MouseButton::Right, event.position, &event.modifiers, false);
        }
    }

    /// The mouse button is up: a selection that was being made is made.
    fn finish_selection(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = &mut self.selection else {
            return;
        };
        if !selection.active {
            return;
        }
        selection.active = false;
        if selection.moved {
            if self.config.copy_on_select {
                self.copy_selection(cx);
            }
        } else {
            // A click that did not move: nothing is selected any more.
            self.selection = None;
        }
        cx.notify();
    }

    /// Handle mouse move events: scrollbar drag and hover.
    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scrollbar_grab.is_some() {
            if event.pressed_button == Some(MouseButton::Left) {
                self.drag_scrollbar(event.position.y, cx);
            } else {
                // The button was released outside the window.
                self.scrollbar_grab = None;
                cx.notify();
            }
        }

        let hovered = self
            .layout
            .get()
            .is_some_and(|layout| layout.scrollbar_strip().contains(&event.position));
        if hovered != self.scrollbar_hovered {
            self.scrollbar_hovered = hovered;
            cx.notify();
        }

        if self.scrollbar_grab.is_none() {
            self.report_motion(event);
        }

        if self.selection.is_some_and(|selection| selection.active) {
            if event.pressed_button != Some(MouseButton::Left) {
                // The button was released outside the window.
                self.finish_selection(cx);
                return;
            }
            // Dragging past the top or bottom scrolls, a row for each move.
            if let Some((_, view_row, screen)) = self.text_position(event.position) {
                if view_row < 0 {
                    self.scroll_to_offset(self.scroll_offset + 1, cx);
                } else if view_row >= screen as i32 {
                    self.scroll_to_offset(self.scroll_offset.saturating_sub(1), cx);
                }
            }
            if let Some((pos, _, _)) = self.text_position(event.position)
                && let Some(selection) = &mut self.selection
                && selection.drag(pos)
            {
                cx.notify();
            }
        }
    }

    /// Handle scroll wheel events.
    ///
    /// A program that asked for mouse reports gets them. On the alternate
    /// screen (less, vim, ...) the wheel sends arrow keys. Otherwise it
    /// scrolls through the history.
    fn on_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(layout) = self.layout.get() else {
            return;
        };

        // Positive = up, towards older lines.
        let delta: f32 = (event.delta.pixel_delta(layout.cell_height).y / layout.cell_height).into();
        let wanted = self.scroll_remainder + delta;
        let lines = wanted.trunc();
        self.scroll_remainder = wanted - lines;
        let lines = lines as i32;
        if lines == 0 {
            return;
        }

        let (cols, rows) = self.state.with_term(|term| (term.columns(), term.screen_lines()));
        let cell = layout.cell_at(event.position, cols, rows);
        if let Some(bytes) = crate::mouse::scroll_report(lines, cell, 0, self.state.mode()) {
            let mut writer = self.stdin_writer.lock();
            let _ = writer.write_all(&bytes);
            let _ = writer.flush();
        } else {
            let offset = self.scroll_state().offset as i64 + lines as i64;
            self.scroll_to_offset(offset.max(0) as usize, cx);
        }
    }

    /// Process pending terminal events.
    ///
    /// This method drains all available events from the event receiver
    /// and handles them appropriately. Note: bytes are processed in the
    /// async reader task, not here.
    fn process_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Process terminal events (from alacritty event proxy)
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                TerminalEvent::Wakeup => {
                    // Terminal has new content - already handled by async task
                }
                TerminalEvent::Bell => {
                    if let Some(ref callback) = self.bell_callback {
                        callback(window, cx);
                    }
                }
                TerminalEvent::Title(title) => {
                    if let Some(ref callback) = self.title_callback {
                        callback(window, cx, &title);
                    }
                }
                TerminalEvent::ClipboardStore(text) => {
                    // OSC 52: a program that selects text itself (tmux,
                    // herdr, vim) hands it over this way, also through ssh.
                    if let Some(ref callback) = self.clipboard_store_callback {
                        callback(window, cx, &text);
                    } else {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }
                TerminalEvent::ClipboardLoad => {
                    // Terminal wants to load data from clipboard
                    // TODO: Implement clipboard integration
                }
                TerminalEvent::Exit => {
                    if let Some(ref callback) = self.exit_callback {
                        callback(window, cx);
                    }
                }
            }
        }
    }

    /// Get the current terminal dimensions.
    ///
    /// # Returns
    ///
    /// A tuple of (columns, rows).
    pub fn dimensions(&self) -> (usize, usize) {
        (self.state.cols(), self.state.rows())
    }

    /// Resize the terminal to new dimensions.
    ///
    /// This method should be called when the terminal view size changes.
    /// It updates the internal grid and notifies the terminal process of the new size.
    ///
    /// # Arguments
    ///
    /// * `cols` - New number of columns
    /// * `rows` - New number of rows
    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.state.resize(cols, rows);
    }

    /// Get the current terminal configuration.
    ///
    /// # Returns
    ///
    /// A reference to the current configuration.
    pub fn config(&self) -> &TerminalConfig {
        &self.config
    }

    /// Get the focus handle for this terminal view.
    ///
    /// # Returns
    ///
    /// A reference to the focus handle.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Update the terminal configuration.
    ///
    /// This method updates the terminal's configuration, including font settings,
    /// padding, and color palette. Changes take effect on the next render.
    ///
    /// # Arguments
    ///
    /// * `config` - The new configuration to apply
    /// * `cx` - The context for triggering a repaint
    pub fn update_config(&mut self, config: TerminalConfig, cx: &mut Context<Self>) {
        // Update renderer with new font settings and palette
        self.renderer.font_family = config.font_family.clone();
        self.renderer.font_size = config.font_size;
        self.renderer.line_height_multiplier = config.line_height_multiplier;
        self.renderer.palette = config.colors.clone();
        self.effects.set_enabled(config.effects);

        // Store the new config
        self.config = config;

        // Trigger a repaint - cell dimensions will be recalculated via measure_cell()
        cx.notify();
    }

    /// Calculate terminal dimensions from pixel bounds and cell size.
    ///
    /// Helper method to determine how many columns and rows fit in the given bounds.
    #[allow(dead_code)]
    fn calculate_dimensions(&self, bounds: Bounds<Pixels>) -> (usize, usize) {
        let width_f32: f32 = bounds.size.width.into();
        let height_f32: f32 = bounds.size.height.into();
        let cell_width_f32: f32 = self.renderer.cell_width.into();
        let cell_height_f32: f32 = self.renderer.cell_height.into();

        let cols = ((width_f32 / cell_width_f32) as usize).max(1);
        let rows = ((height_f32 / cell_height_f32) as usize).max(1);
        (cols, rows)
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Process any pending events
        self.process_events(window, cx);

        // Get terminal state and renderer for rendering
        let state_arc = self.state.term_arc();
        let renderer = self.renderer.clone();
        let resize_callback = self.resize_callback.clone();
        let padding = self.config.padding;
        let layout = self.layout.clone();
        let archive = self.archive.clone();
        let graphics = self.graphics.clone();
        let scroll_offset = self.scroll_offset;
        let minimap = self.config.minimap;
        let size_lock = self.config.size_lock.clone();
        let slider_alpha = if self.scrollbar_grab.is_some() {
            0.26
        } else if self.scrollbar_hovered {
            0.18
        } else {
            0.10
        };

        // Text effects: the cells to draw differently in this frame. While
        // any effect runs, keep drawing frames.
        let selected = self.selection_range();
        let effects = self.effects.frame(Instant::now());
        if self.effects.active() {
            window.request_animation_frame();
        }

        div()
            .size_full()
            .bg(rgb(0x1e1e1e))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_mouse_down))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_right_mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::on_right_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .child(
                canvas(
                    move |bounds, _window, _cx| bounds,
                    move |bounds, _, window, cx| {
                        // Measure actual cell dimensions from the font
                        let mut measured_renderer = renderer.clone();
                        measured_renderer.measure_cell(window);

                        // Calculate available space after padding
                        let full_width: f32 =
                            (bounds.size.width - padding.left - padding.right).into();
                        // The minimap takes its width from the text. The plain
                        // scrollbar lies over the padding and the last cells.
                        let minimap_width = if minimap {
                            scrollbar::width(full_width, measured_renderer.cell_width.into())
                        } else {
                            0.0
                        };
                        let available_width = full_width - minimap_width;
                        let available_height: f32 =
                            (bounds.size.height - padding.top - padding.bottom).into();
                        let cell_width_f32: f32 = measured_renderer.cell_width.into();
                        let cell_height_f32: f32 = measured_renderer.cell_height.into();

                        let cols = ((available_width / cell_width_f32) as usize).max(1);
                        let rows = ((available_height / cell_height_f32) as usize).max(1);
                        let locked = size_lock.as_ref().and_then(|lock| *lock.lock());
                        let (cols, rows) = locked.unwrap_or((cols, rows));

                        // Helper struct implementing Dimensions for resize
                        struct TermSize {
                            cols: usize,
                            rows: usize,
                        }
                        impl Dimensions for TermSize {
                            fn total_lines(&self) -> usize {
                                self.rows
                            }
                            fn screen_lines(&self) -> usize {
                                self.rows
                            }
                            fn columns(&self) -> usize {
                                self.cols
                            }
                            fn last_column(&self) -> alacritty_terminal::index::Column {
                                alacritty_terminal::index::Column(self.cols.saturating_sub(1))
                            }
                            fn bottommost_line(&self) -> alacritty_terminal::index::Line {
                                alacritty_terminal::index::Line(self.rows as i32 - 1)
                            }
                            fn topmost_line(&self) -> alacritty_terminal::index::Line {
                                alacritty_terminal::index::Line(0)
                            }
                        }

                        // Resize terminal if dimensions changed
                        let mut term = state_arc.lock();
                        let current_cols = term.columns();
                        let current_rows = term.screen_lines();
                        if cols != current_cols || rows != current_rows {
                            // Notify the PTY about the resize
                            if let Some(ref callback) = resize_callback {
                                let scale = window.scale_factor();
                                let pixels = |cells: usize, cell: f32| (cells as f32 * cell * scale).min(65535.0) as u16;
                                callback(cols, rows, pixels(cols, cell_width_f32), pixels(rows, cell_height_f32));
                            }
                            term.resize(TermSize { cols, rows });
                        }

                        // Paint the terminal with measured dimensions
                        let mut archive = archive.borrow_mut();
                        archive.set_width(cols);
                        measured_renderer.paint(
                            bounds,
                            padding,
                            &term,
                            &archive,
                            &mut graphics.borrow_mut(),
                            scroll_offset,
                            selected,
                            &effects,
                            window,
                            cx,
                        );

                        let painted = Layout {
                            bounds,
                            padding,
                            cell_width: measured_renderer.cell_width,
                            cell_height: measured_renderer.cell_height,
                            minimap_width: px(if minimap { minimap_width } else { scrollbar::PLAIN_WIDTH }),
                            scale: window.scale_factor(),
                        };
                        layout.set(Some(painted));
                        measured_renderer.paint_minimap(
                            painted.scrollbar_strip(),
                            &term,
                            &archive,
                            scroll_offset,
                            minimap,
                            // With no picture behind it the slider must be
                            // easier to see.
                            if minimap { slider_alpha } else { slider_alpha * 2.2 },
                            window,
                        );
                    },
                )
                .size_full(),
            )
    }
}

// Tests are omitted due to macro expansion issues with the test attribute
// in this configuration. Integration tests can be added separately.
