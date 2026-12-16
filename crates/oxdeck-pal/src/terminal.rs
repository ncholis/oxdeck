//! Built-in terminal: a pseudo console and its screen. The UI draws it and sends input.
use crate::{PalError, Result};
use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    event_loop::{EventLoop, EventLoopSender, Msg},
    grid::{Dimensions, Scroll},
    index::{Column, Point, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{Config, TermMode, cell::Flags, color::Colors, viewport_to_point},
    tty::{self, Options, Shell},
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
};
use oxdeck_core::AppCard;
use std::{
    borrow::Cow,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

/// Screen background.
pub const BACKGROUND: [u8; 3] = [11, 14, 20];
const FOREGROUND: [u8; 3] = [230, 237, 243];
const ANSI: [[u8; 3]; 16] = [
    [42, 49, 62],
    [255, 107, 94],
    [126, 200, 120],
    [227, 160, 8],
    [106, 160, 240],
    [198, 134, 232],
    [86, 194, 206],
    [200, 208, 220],
    [104, 115, 131],
    [255, 140, 126],
    [156, 222, 148],
    [245, 190, 70],
    [146, 188, 255],
    [218, 168, 246],
    [128, 218, 228],
    [240, 244, 250],
];

#[derive(Default)]
struct Shared {
    sender: OnceLock<EventLoopSender>,
    wake: OnceLock<Box<dyn Fn() + Send + Sync>>,
    exited: AtomicBool,
    size: Mutex<Option<WindowSize>>,
}

impl Shared {
    fn send(&self, message: Msg) {
        // A closed channel means the terminal has already ended.
        if let Some(sender) = self.sender.get() {
            let _ = sender.send(message);
        }
    }

    fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        self.send(Msg::Input(bytes.into()));
    }
}

#[derive(Clone)]
struct Proxy(Arc<Shared>);

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => self.0.write(text.into_bytes()),
            Event::ColorRequest(index, reply) => {
                let [r, g, b] = indexed(index, &Colors::default());
                self.0.write(reply(Rgb { r, g, b }).into_bytes());
            }
            Event::TextAreaSizeRequest(reply) => {
                let size = self.0.size.lock().ok().and_then(|size| *size);
                if let Some(size) = size {
                    self.0.write(reply(size).into_bytes());
                }
            }
            Event::ChildExit(_) | Event::Exit => self.0.exited.store(true, Ordering::Release),
            // Programs may not touch the clipboard on their own: it can hold secrets.
            Event::ClipboardLoad(..) | Event::ClipboardStore(..) => return,
            _ => {}
        }
        if let Some(wake) = self.0.wake.get() {
            wake();
        }
    }
}

struct Size {
    columns: usize,
    lines: usize,
}
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }
    fn screen_lines(&self) -> usize {
        self.lines
    }
    fn columns(&self) -> usize {
        self.columns
    }
}

/// One character cell with resolved colours.
#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(missing_docs)]
pub struct Cell {
    pub c: char,
    pub fg: [u8; 3],
    /// None is the screen background.
    pub bg: Option<[u8; 3]>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// Second half of a wide character, which draws nothing itself.
    pub spacer: bool,
    pub selected: bool,
}

/// How to draw the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Cursor {
    Block,
    Beam,
    Underline,
}

/// Visible lines from top to bottom.
pub struct Screen {
    /// Every line has the same number of cells.
    pub lines: Vec<Vec<Cell>>,
    /// Column, line and shape, unless hidden or scrolled away.
    pub cursor: Option<(usize, usize, Cursor)>,
}

/// Input modes requested by the running program.
#[derive(Debug, Clone, Copy, Default)]
pub struct Mode {
    /// Arrow keys use the application encoding.
    pub app_cursor: bool,
    /// Pastes must be wrapped.
    pub bracketed_paste: bool,
    /// Mouse buttons are reported in SGR encoding.
    pub mouse: bool,
    /// Mouse drags are reported as well.
    pub drag: bool,
    /// A full-screen program without scrollback is running.
    pub full_screen: bool,
}

/// Shared handle to a running terminal.
#[derive(Clone)]
pub struct Terminal {
    term: Arc<FairMutex<Term<Proxy>>>,
    shared: Arc<Shared>,
}

impl Terminal {
    /// Start the profile's program. `contain` receives its PID before any output is read.
    pub(crate) fn start(card: &AppCard, contain: impl FnOnce(u32) -> Result<()>) -> Result<Self> {
        card.validate()?;
        let program = card
            .executable_path
            .to_str()
            .ok_or_else(|| PalError::Unsupported(card.executable_path.clone()))?;
        // Windows receives one command line, where an unquoted path could name another file.
        let program = if cfg!(windows) {
            // cmd.exe would also read "/cmd.exe" in a path as its /c switch.
            format!("\"{}\"", program.replace('/', "\\"))
        } else {
            program.to_owned()
        };
        let mut env = std::collections::HashMap::from([
            ("TERM".to_owned(), "xterm-256color".to_owned()),
            ("COLORTERM".to_owned(), "truecolor".to_owned()),
        ]);
        env.extend(card.env_vars.clone());
        let options = Options {
            shell: Some(Shell::new(program, card.args.clone())),
            working_directory: card.working_dir.clone().or_else(home),
            drain_on_exit: true,
            env,
            #[cfg(windows)]
            escape_args: true,
        };
        let size = WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 8,
            cell_height: 16,
        };
        let pty = tty::new(&options, size, 0)?;
        #[cfg(windows)]
        let pid = pty.child_watcher().pid().map(u32::from);
        #[cfg(not(windows))]
        let pid = Some(pty.child().id());
        contain(pid.ok_or(PalError::Policy("The terminal program did not start"))?)?;
        let shared = Arc::new(Shared::default());
        let proxy = Proxy(Arc::clone(&shared));
        let dimensions = Size {
            columns: 80,
            lines: 24,
        };
        let config = Config {
            scrolling_history: 10_000,
            ..Default::default()
        };
        let term = Arc::new(FairMutex::new(Term::new(
            config,
            &dimensions,
            proxy.clone(),
        )));
        let events = EventLoop::new(Arc::clone(&term), proxy, pty, true, false)?;
        let _ = shared.sender.set(events.channel());
        // The thread owns the pseudo console and closes it on shutdown.
        drop(events.spawn());
        Ok(Self { term, shared })
    }

    /// End the session and its pseudo console.
    pub(crate) fn shutdown(&self) {
        self.shared.send(Msg::Shutdown);
    }

    /// Whether the program has ended.
    pub fn exited(&self) -> bool {
        self.shared.exited.load(Ordering::Acquire)
    }

    /// Call this from any thread when the screen changes. Only the first call counts.
    pub fn on_change(&self, wake: impl Fn() + Send + Sync + 'static) {
        let _ = self.shared.wake.set(Box::new(wake));
    }

    /// Send keyboard or mouse input and return to the latest output.
    pub fn input(&self, bytes: Vec<u8>) {
        self.term.lock().scroll_display(Scroll::Bottom);
        self.shared.write(bytes);
    }

    /// Send clipboard text as typed input.
    pub fn paste(&self, text: &str) {
        self.input(paste(text, self.mode().bracketed_paste));
    }

    /// Fit the screen to a pane. `cell` is in physical pixels.
    pub fn resize(&self, columns: u16, lines: u16, cell: [u16; 2]) {
        let next = WindowSize {
            num_lines: lines.max(1),
            num_cols: columns.max(2),
            cell_width: cell[0],
            cell_height: cell[1],
        };
        let Ok(mut size) = self.shared.size.lock() else {
            return;
        };
        if size.is_some_and(|old| (old.num_lines, old.num_cols) == (next.num_lines, next.num_cols))
        {
            return;
        }
        *size = Some(next);
        drop(size);
        self.term.lock().resize(Size {
            columns: next.num_cols.into(),
            lines: next.num_lines.into(),
        });
        self.shared.send(Msg::Resize(next));
    }

    /// Move through the scrollback. Positive goes back.
    pub fn scroll(&self, lines: i32) {
        self.term.lock().scroll_display(Scroll::Delta(lines));
    }

    /// Input modes at this moment.
    pub fn mode(&self) -> Mode {
        let mode = *self.term.lock().mode();
        let sgr = mode.contains(TermMode::SGR_MOUSE);
        Mode {
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            mouse: sgr && mode.intersects(TermMode::MOUSE_MODE),
            drag: sgr && mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION),
            full_screen: mode.contains(TermMode::ALT_SCREEN),
        }
    }

    /// Start selecting at a cell. Two clicks select words and three select lines.
    pub fn select(&self, column: usize, line: usize, right_half: bool, clicks: u8) {
        let mut term = self.term.lock();
        let kind = match clicks {
            2 => SelectionType::Semantic,
            3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        let point = viewport_to_point(
            term.grid().display_offset(),
            Point::new(line, Column(column)),
        );
        term.selection = Some(Selection::new(kind, point, side(right_half)));
    }

    /// Extend the selection to a cell.
    pub fn select_to(&self, column: usize, line: usize, right_half: bool) {
        let mut term = self.term.lock();
        let point = viewport_to_point(
            term.grid().display_offset(),
            Point::new(line, Column(column)),
        );
        if let Some(selection) = &mut term.selection {
            selection.update(point, side(right_half));
        }
    }

    /// Take the selected text, clearing the selection.
    pub fn take_selection(&self) -> Option<String> {
        let mut term = self.term.lock();
        let text = term.selection_to_string().filter(|text| !text.is_empty());
        term.selection = None;
        text
    }

    /// Copy the visible screen.
    pub fn screen(&self) -> Screen {
        let term = self.term.lock();
        let content = term.renderable_content();
        let columns = term.columns();
        let offset = content.display_offset as i32;
        let mut lines: Vec<Vec<Cell>> = Vec::with_capacity(term.screen_lines());
        for item in content.display_iter {
            let flags = item.flags;
            let mut fg = resolve(item.fg, content.colors);
            let mut bg = match item.bg {
                Color::Named(NamedColor::Background) => None,
                color => Some(resolve(color, content.colors)),
            };
            if flags.contains(Flags::DIM) {
                fg = fg.map(|n| (u16::from(n) * 2 / 3) as u8);
            }
            if flags.contains(Flags::INVERSE) {
                (fg, bg) = (bg.unwrap_or(BACKGROUND), Some(fg));
            }
            let cell = Cell {
                c: if flags.contains(Flags::HIDDEN) {
                    ' '
                } else {
                    item.c
                },
                fg,
                bg,
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                underline: flags.intersects(Flags::ALL_UNDERLINES),
                strike: flags.contains(Flags::STRIKEOUT),
                spacer: flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER),
                selected: content
                    .selection
                    .is_some_and(|range| range.contains(item.point)),
            };
            if item.point.column.0 == 0 {
                lines.push(Vec::with_capacity(columns));
            }
            if let Some(line) = lines.last_mut() {
                line.push(cell);
            }
        }
        let shape = match content.cursor.shape {
            CursorShape::Hidden => None,
            CursorShape::Beam => Some(Cursor::Beam),
            CursorShape::Underline => Some(Cursor::Underline),
            _ => Some(Cursor::Block),
        };
        let line = content.cursor.point.line.0 + offset;
        let cursor = shape
            .filter(|_| (0..lines.len() as i32).contains(&line))
            .map(|shape| (content.cursor.point.column.0, line as usize, shape));
        Screen { lines, cursor }
    }
}

fn side(right_half: bool) -> Side {
    if right_half { Side::Right } else { Side::Left }
}

fn paste(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        // Text could otherwise end the bracket early and run as commands.
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
    } else {
        text.into_bytes()
    }
}

fn resolve(color: Color, colors: &Colors) -> [u8; 3] {
    match color {
        Color::Spec(Rgb { r, g, b }) => [r, g, b],
        Color::Indexed(index) => indexed(index.into(), colors),
        Color::Named(name) => indexed(name as usize, colors),
    }
}

fn indexed(index: usize, colors: &Colors) -> [u8; 3] {
    if index < 269
        && let Some(Rgb { r, g, b }) = colors[index]
    {
        return [r, g, b];
    }
    let level = |n: usize| if n == 0 { 0 } else { (n * 40 + 55) as u8 };
    match index {
        0..16 => ANSI[index],
        16..232 => {
            let n = index - 16;
            [level(n / 36), level(n / 6 % 6), level(n % 6)]
        }
        232..256 => [(index - 232) as u8 * 10 + 8; 3],
        i if i == NamedColor::Background as usize => BACKGROUND,
        i if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
            ANSI[i - NamedColor::DimBlack as usize].map(|n| (u16::from(n) * 2 / 3) as u8)
        }
        _ => FOREGROUND,
    }
}

fn home() -> Option<PathBuf> {
    std::env::home_dir().filter(|path| path.is_dir())
}

/// The user's preferred command shell.
pub fn default_shell() -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates = {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut all: Vec<_> = std::env::split_paths(&path)
            .map(|dir| dir.join("pwsh.exe"))
            .collect();
        if let Some(root) = std::env::var_os("SystemRoot") {
            all.push(PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
        }
        all
    };
    #[cfg(not(windows))]
    let candidates = [
        std::env::var_os("SHELL").unwrap_or_default().into(),
        PathBuf::from("/bin/zsh"),
    ];
    candidates
        .into_iter()
        .find(|path| crate::resolve_application(path).is_ok())
}

/// Whether an executable expects a console instead of opening windows.
pub fn is_console(path: &std::path::Path) -> bool {
    #[cfg(not(windows))]
    return path.is_file();
    #[cfg(windows)]
    {
        use std::io::{Read, Seek, SeekFrom};
        let subsystem = || -> std::io::Result<u16> {
            let mut file = std::fs::File::open(path)?;
            let mut offset = [0; 4];
            file.seek(SeekFrom::Start(0x3c))?;
            file.read_exact(&mut offset)?;
            // Signature (4), file header (20), then Subsystem at 68 for PE32 and PE32+.
            file.seek(SeekFrom::Start(u64::from(u32::from_le_bytes(offset)) + 92))?;
            let mut value = [0; 2];
            file.read_exact(&mut value)?;
            Ok(u16::from_le_bytes(value))
        };
        subsystem().is_ok_and(|value| value == 3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_text_cannot_leave_the_bracket() {
        assert_eq!(paste("a\r\nb\nc", false), b"a\rb\rc");
        assert_eq!(
            paste("x\x1b[201~\nrm", true),
            b"\x1b[200~x[201~\rrm\x1b[201~"
        );
    }

    #[test]
    fn palette_covers_every_index() {
        let colors = Colors::default();
        assert_eq!(indexed(196, &colors), [255, 0, 0]);
        assert_eq!(indexed(255, &colors), [238; 3]);
        assert_eq!(
            indexed(NamedColor::Background as usize, &colors),
            BACKGROUND
        );
        for index in 0..300 {
            indexed(index, &colors);
        }
    }

    #[cfg(windows)]
    #[test]
    fn console_programs_are_recognized() {
        let system =
            PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default()).join("System32");
        assert!(is_console(&system.join("cmd.exe")));
        assert!(!is_console(&system.join("charmap.exe")));
        assert!(!is_console(&system.join("missing.exe")));
    }
}
