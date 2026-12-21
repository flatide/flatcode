use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::term::cell::Cell;
use alacritty_terminal::term::{Config, Osc52, TermDamage, TermMode};
use alacritty_terminal::{Grid, Term};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, ExitStatus};
use std::rc::Rc;
use std::time::Instant;
use vte::ansi::Processor;

#[cfg(unix)]
use rustix::{fs, process, termios};

const SCROLLBACK_ROWS: usize = 1000;
const IO_CHUNK: usize = 8192;
const IO_CHUNKS_PER_POLL: usize = 8;

fn clipboard_text(text: &str, bracketed: bool) -> Cow<'_, str> {
    // A desktop copy can contain terminal commands, including a paste end marker.
    let mut text = if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        Cow::Owned(crate::clipboard::source_text(text, 0..text.len()))
    } else {
        Cow::Borrowed(text)
    };
    // Ctrl+C without a selection copies a whole line, including its terminator.
    // Don't submit it as a command in shells that interpret newlines as Enter.
    if !bracketed {
        match &mut text {
            Cow::Borrowed(s) => *s = s.trim_end_matches(['\r', '\n']),
            Cow::Owned(s) => s.truncate(s.trim_end_matches(['\r', '\n']).len()),
        }
    }
    text
}

// Pane heights include the title. Keep a shell output row and enough space
// above it for source, debugger title and output whenever the window permits.
pub fn pane_height(body: usize, preferred: Option<usize>) -> usize {
    let minimum = 2.min(body.saturating_sub(1));
    let maximum = body.saturating_sub(3).max(minimum);
    preferred
        .unwrap_or_else(|| body.div_ceil(2))
        .clamp(minimum, maximum)
}

#[derive(Clone, Copy)]
struct ShellSize {
    rows: u16,
    cols: u16,
}

impl ShellSize {
    fn new((width, content_rows): (u16, u16)) -> Self {
        // A wide character occupies two cells even when the outer view clips it.
        Self {
            rows: content_rows.max(1),
            cols: width.max(2),
        }
    }

    #[cfg(unix)]
    fn winsize(self) -> termios::Winsize {
        termios::Winsize {
            ws_row: self.rows,
            ws_col: self.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }
}

impl Dimensions for ShellSize {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        usize::from(self.rows)
    }
    fn columns(&self) -> usize {
        usize::from(self.cols)
    }
}

// Programs such as pagers ask the terminal for its identity and cursor position.
// Reply on the inner PTY so the outer terminal stays under the editor's control.
#[derive(Default, Clone)]
struct TerminalInput {
    pending: Rc<RefCell<VecDeque<u8>>>,
}

impl EventListener for TerminalInput {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(reply) = event {
            let mut pending = self.pending.borrow_mut();
            if pending.len() < IO_CHUNK * IO_CHUNKS_PER_POLL {
                pending.extend(reply.bytes());
            }
        }
    }
}

// The ANSI processor handles standard DSR. Some programs use the DEC-private
// cursor report (CSI ? 6 n), which needs a reply at that exact point in the stream.
#[derive(Default)]
struct PrivateCursorQuery(bool);

impl vte::Perform for PrivateCursorQuery {
    fn csi_dispatch(&mut self, params: &vte::Params, prefix: &[u8], ignore: bool, command: char) {
        self.0 = !ignore
            && command == 'n'
            && prefix == b"?"
            && params.iter().next().and_then(|p| p.first()) == Some(&6);
    }

    fn terminated(&self) -> bool {
        self.0
    }
}

impl TerminalInput {
    fn report_wheel(&self, mode: TermMode, button: u8, col: u16, row: u16) {
        // Mouse reports count cells from 1. Older encodings add 32 to each field.
        let x = u32::from(col) + 1;
        let y = u32::from(row) + 1;
        let mut pending = self.pending.borrow_mut();
        if mode.contains(TermMode::SGR_MOUSE) {
            pending.extend(format!("\x1b[<{button};{x};{y}M").bytes());
        } else if mode.contains(TermMode::UTF8_MOUSE) {
            if x <= 2015 && y <= 2015 {
                pending.extend([0x1b, b'[', b'M', button + 32]);
                for coord in [x, y] {
                    let ch = char::from_u32(coord + 32).unwrap();
                    pending.extend(ch.encode_utf8(&mut [0; 4]).bytes());
                }
            }
        } else if x <= 223 && y <= 223 {
            pending.extend([
                0x1b,
                b'[',
                b'M',
                button + 32,
                (x + 32) as u8,
                (y + 32) as u8,
            ]);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShellPane {
    Hidden,
    Unfocused,
    Focused,
}

pub struct Shell {
    child: Child,
    master: File,
    term: Term<TerminalInput>,
    parser: Processor,
    queries: vte::Parser,
    input: TerminalInput,
    pub pane: ShellPane,
}

impl Shell {
    #[cfg(unix)]
    pub fn open(directory: &Path, content_size: (u16, u16)) -> io::Result<Self> {
        use std::os::unix::process::CommandExt;
        use std::process::Command;

        let size = ShellSize::new(content_size);
        let pty = rustix_openpty::openpty(None, Some(&size.winsize()))?;
        let master = File::from(pty.controller);
        fs::fcntl_setfl(&master, fs::fcntl_getfl(&master)? | fs::OFlags::NONBLOCK)?;
        let tty = File::from(pty.user);
        let program = std::env::var_os("SHELL")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "/bin/sh".into());
        let mut command = Command::new(program);
        command
            .arg("-i")
            .current_dir(directory)
            .env("TERM", "xterm-256color")
            .env_remove("COLUMNS")
            .env_remove("LINES")
            .stdin(tty.try_clone()?)
            .stdout(tty.try_clone()?)
            .stderr(tty);
        // SAFETY: stdio is already connected to the slave. Only the setsid and
        // ioctl syscalls run between fork and exec, with no allocations or locks.
        unsafe {
            command.pre_exec(|| {
                process::setsid()?;
                process::ioctl_tiocsctty(rustix::stdio::stdin())?;
                Ok(())
            });
        }
        let config = Config {
            scrolling_history: SCROLLBACK_ROWS,
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        let input = TerminalInput::default();
        Ok(Self {
            child: command.spawn()?,
            master,
            term: Term::new(config, &size, input.clone()),
            parser: Processor::new(),
            queries: vte::Parser::new(),
            input,
            pane: ShellPane::Focused,
        })
    }

    #[cfg(not(unix))]
    pub fn open(_: &Path, _: (u16, u16)) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the embedded shell requires a Unix terminal",
        ))
    }

    pub fn damaged_rows(&mut self) -> Vec<usize> {
        let height = self.term.screen_lines();
        match self.term.damage() {
            TermDamage::Full => (0..height).collect(),
            TermDamage::Partial(lines) => lines.map(|line| line.line).collect(),
        }
    }

    pub fn reset_damage(&mut self) {
        self.term.reset_damage();
    }

    pub fn screen(&self) -> &Grid<Cell> {
        self.term.grid()
    }

    pub fn cursor(&self) -> Option<(usize, usize)> {
        let grid = self.screen();
        let point = grid.cursor.point;
        (grid.display_offset() == 0 && self.term.mode().contains(TermMode::SHOW_CURSOR))
            .then_some((point.column.0, point.line.0 as usize))
    }

    pub fn resize(&mut self, content_size: (u16, u16)) -> io::Result<()> {
        let size = ShellSize::new(content_size);
        if self.term.columns() != size.columns() || self.term.screen_lines() != size.screen_lines()
        {
            #[cfg(unix)]
            termios::tcsetwinsize(&self.master, size.winsize())?;
            self.term.resize(size);
        }
        Ok(())
    }

    pub fn scroll_history(&mut self, delta: isize) {
        self.term.scroll_display(Scroll::Delta(-delta as i32));
    }

    pub fn wheel(&mut self, delta: isize, col: u16, row: u16, modifiers: KeyModifiers) {
        let mode = *self.term.mode();
        if self.screen().display_offset() == 0 && mode.intersects(TermMode::MOUSE_MODE) {
            let button = if delta < 0 { 64 } else { 65 };
            let button = button
                | (u8::from(modifiers.contains(KeyModifiers::SHIFT)) << 2)
                | (u8::from(modifiers.contains(KeyModifiers::ALT)) << 3)
                | (u8::from(modifiers.contains(KeyModifiers::CONTROL)) << 4);
            self.input.report_wheel(mode, button, col, row);
        } else if mode.contains(TermMode::ALT_SCREEN) {
            // Pagers without mouse tracking scroll using their normal cursor keys.
            let key = if delta < 0 {
                KeyCode::Up
            } else {
                KeyCode::Down
            };
            let arrow = key_sequence(KeyEvent::from(key), mode.contains(TermMode::APP_CURSOR));
            let mut pending = self.input.pending.borrow_mut();
            for _ in 0..delta.unsigned_abs() {
                pending.extend(arrow.bytes());
            }
        } else {
            self.scroll_history(delta);
        }
    }

    pub fn key(&mut self, key: KeyEvent) {
        let mode = *self.term.mode();
        if key.modifiers == KeyModifiers::SHIFT && !mode.contains(TermMode::ALT_SCREEN) {
            let page = self.term.screen_lines() as isize;
            match key.code {
                KeyCode::PageUp => {
                    self.scroll_history(-page);
                    return;
                }
                KeyCode::PageDown => {
                    self.scroll_history(page);
                    return;
                }
                _ => {}
            }
        }
        let keys = key_sequence(key, mode.contains(TermMode::APP_CURSOR));
        if !keys.is_empty() {
            self.term.scroll_display(Scroll::Bottom);
            self.input.pending.borrow_mut().extend(keys.bytes());
        }
    }

    pub fn paste_clipboard(&mut self, text: &str) {
        let text = clipboard_text(text, self.term.mode().contains(TermMode::BRACKETED_PASTE));
        if !text.is_empty() {
            self.paste(&text);
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.term.scroll_display(Scroll::Bottom);
        let bracketed = self.term.mode().contains(TermMode::BRACKETED_PASTE);
        let mut input = self.input.pending.borrow_mut();
        if bracketed {
            input.extend(b"\x1b[200~");
            input.extend(text.bytes());
            input.extend(b"\x1b[201~");
        } else {
            input.extend(text.replace("\r\n", "\n").replace('\n', "\r").bytes());
        }
    }

    fn process_output(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let mut query = PrivateCursorQuery::default();
            let read = self.queries.advance_until_terminated(&mut query, bytes);
            self.parser.advance(&mut self.term, &bytes[..read]);
            bytes = &bytes[read..];
            if query.0 {
                if self.parser.sync_bytes_count() > 0 {
                    self.parser.stop_sync(&mut self.term);
                }
                let p = self.screen().cursor.point;
                self.input.send_event(Event::PtyWrite(format!(
                    "\x1b[?{};{}R",
                    p.line + 1,
                    p.column + 1
                )));
            }
        }
    }

    pub fn poll(&mut self) -> io::Result<(bool, Option<ExitStatus>)> {
        let mut changed = false;
        let mut buf = [0; IO_CHUNK];
        // Bound work per frame, including when a hidden command floods its PTY.
        for _ in 0..IO_CHUNKS_PER_POLL {
            match self.master.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    self.process_output(&buf[..n]);
                    changed = true;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                #[cfg(unix)]
                Err(e) if e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => break,
                Err(e) => return Err(e),
            }
        }
        if self
            .parser
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|end| end <= Instant::now())
        {
            self.parser.stop_sync(&mut self.term);
            changed = true;
        }
        let status = self.child.try_wait()?;
        if status.is_none() {
            let mut pending = self.input.pending.borrow_mut();
            for _ in 0..IO_CHUNKS_PER_POLL {
                let (bytes, _) = pending.as_slices();
                if bytes.is_empty() {
                    break;
                }
                match self.master.write(&bytes[..bytes.len().min(IO_CHUNK)]) {
                    Ok(0) => break,
                    Ok(n) => {
                        pending.drain(..n);
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => return Err(e),
                }
            }
        }
        Ok((changed, status))
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        #[cfg(unix)]
        {
            // Hang up the foreground job and let the shell notify its other jobs.
            if let Ok(group) = termios::tcgetpgrp(&self.master) {
                let _ = process::kill_process_group(group, process::Signal::HUP);
            }
            let _ =
                process::kill_process(process::Pid::from_child(&self.child), process::Signal::HUP);
            for _ in 0..10 {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn key_sequence(key: KeyEvent, application_cursor: bool) -> String {
    use KeyCode::*;
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let cursor_key = |letter, ss3| {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{letter}")
        } else if ss3 {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[{letter}")
        }
    };
    let tilde = |n| {
        if modifier > 1 {
            format!("\x1b[{n};{modifier}~")
        } else {
            format!("\x1b[{n}~")
        }
    };
    let ch = match key.code {
        Char(c) if ctrl => match c.to_ascii_uppercase() {
            '@'..='_' => char::from((c.to_ascii_uppercase() as u8) & 0x1f),
            ' ' | '2' => '\0',
            '3'..='7' => char::from(c as u8 - b'3' + 0x1b),
            '8' | '?' => '\x7f',
            '/' => '\x1f',
            _ => return String::new(),
        },
        Char(c) => c,
        Enter => '\r',
        Tab => '\t',
        BackTab => return "\x1b[Z".into(),
        Backspace if ctrl => '\x08',
        Backspace => '\x7f',
        Esc => '\x1b',
        Null => '\0',
        Up => return cursor_key('A', application_cursor),
        Down => return cursor_key('B', application_cursor),
        Right => return cursor_key('C', application_cursor),
        Left => return cursor_key('D', application_cursor),
        Home => return cursor_key('H', application_cursor),
        End => return cursor_key('F', application_cursor),
        Insert => return tilde(2),
        Delete => return tilde(3),
        PageUp => return tilde(5),
        PageDown => return tilde(6),
        F(n @ 1..=4) => return cursor_key(char::from(b'P' + n - 1), true),
        F(n @ 5..=12) => return tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)]),
        _ => return String::new(),
    };
    if alt {
        format!("\x1b{ch}")
    } else {
        ch.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_paste_does_not_submit_a_copied_line_to_an_unbracketed_shell() {
        assert_eq!(clipboard_text("echo 한글\r\n", false), "echo 한글");
        assert_eq!(clipboard_text("a\nb\n", false), "a\nb");
        assert_eq!(clipboard_text("a\nb\n", true), "a\nb\n");
        assert!(clipboard_text("", true).is_empty());
    }

    #[test]
    fn clipboard_paste_strips_terminal_commands_including_the_paste_end_marker() {
        let text = "\x1b[31m한글\x1b[0m\tA\x1b[201~B\x03\r\n";
        assert_eq!(clipboard_text(text, true), "한글\tAB\r\n");
        assert_eq!(clipboard_text(text, false), "한글\tAB");
    }

    #[test]
    fn shell_height_clamps_the_divider_even_in_tiny_windows() {
        for (body, minimum, default, maximum) in [
            (0, 0, 0, 0),
            (1, 0, 0, 0),
            (2, 1, 1, 1),
            (3, 2, 2, 2),
            (4, 2, 2, 2),
            (5, 2, 2, 2),
            (6, 2, 3, 3),
            (22, 2, 11, 19),
        ] {
            assert_eq!(pane_height(body, Some(0)), minimum);
            assert_eq!(pane_height(body, None), default);
            assert_eq!(pane_height(body, Some(usize::MAX)), maximum);
        }
    }

    #[test]
    fn a_one_column_view_can_receive_wide_shell_output() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::index::{Column, Line};

        let mut term = Term::new(Config::default(), &ShellSize::new((1, 1)), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, "한글".as_bytes());
        assert_eq!(term.grid()[Line(0)][Column(0)].c, '글');
    }

    #[test]
    fn wheel_reports_respect_the_childs_coordinate_encoding() {
        let input = TerminalInput::default();
        input.report_wheel(TermMode::empty(), 64, 222, 0);
        input.report_wheel(TermMode::empty(), 64, 223, 0);
        assert_eq!(
            input.pending.borrow_mut().drain(..).collect::<Vec<_>>(),
            b"\x1b[M\x60\xff!"
        );

        input.report_wheel(TermMode::UTF8_MOUSE, 65, 222, 1);
        input.report_wheel(TermMode::UTF8_MOUSE, 65, 2015, 1);
        assert_eq!(
            input.pending.borrow_mut().drain(..).collect::<Vec<_>>(),
            "\x1b[Maÿ\"".as_bytes()
        );
    }
}
