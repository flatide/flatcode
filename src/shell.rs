use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::num::NonZeroU16;
use std::path::Path;
use std::process::{Child, ExitStatus};
use vt100::{MouseProtocolEncoding, MouseProtocolMode, Parser, Screen};

#[cfg(unix)]
use rustix::{fs, process, termios};

const SCROLLBACK_ROWS: usize = 1000;
const IO_CHUNK: usize = 8192;
const IO_CHUNKS_PER_POLL: usize = 8;

// Pane heights include the title. Keep a shell output row and enough space
// above it for source, debugger title and output whenever the window permits.
pub fn pane_height(body: usize, preferred: Option<usize>) -> usize {
    let minimum = 2.min(body.saturating_sub(1));
    let maximum = body.saturating_sub(3).max(minimum);
    preferred
        .unwrap_or_else(|| body.div_ceil(2))
        .clamp(minimum, maximum)
}

fn dimensions((width, content_rows): (u16, u16)) -> (NonZeroU16, NonZeroU16) {
    (
        NonZeroU16::new(content_rows).unwrap_or(NonZeroU16::MIN),
        // A wide character occupies two cells even when the outer view clips it.
        NonZeroU16::new(width.max(2)).unwrap(),
    )
}

#[cfg(unix)]
fn winsize(rows: NonZeroU16, cols: NonZeroU16) -> termios::Winsize {
    termios::Winsize {
        ws_row: rows.get(),
        ws_col: cols.get(),
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

// Programs such as pagers ask the terminal for its identity and cursor position.
// Reply on the inner PTY so the outer terminal stays under the editor's control.
#[derive(Default)]
struct TerminalInput {
    pending: VecDeque<u8>,
}

impl TerminalInput {
    fn report_wheel(&mut self, encoding: MouseProtocolEncoding, button: u8, col: u16, row: u16) {
        // Mouse reports count cells from 1. Older encodings add 32 to each field.
        let x = u32::from(col) + 1;
        let y = u32::from(row) + 1;
        match encoding {
            MouseProtocolEncoding::Sgr => {
                self.pending
                    .extend(format!("\x1b[<{button};{x};{y}M").bytes());
            }
            MouseProtocolEncoding::Default if x <= 223 && y <= 223 => {
                self.pending.extend([
                    0x1b,
                    b'[',
                    b'M',
                    button + 32,
                    (x + 32) as u8,
                    (y + 32) as u8,
                ]);
            }
            MouseProtocolEncoding::Utf8 if x <= 2015 && y <= 2015 => {
                self.pending.extend([0x1b, b'[', b'M', button + 32]);
                for coord in [x, y] {
                    let ch = char::from_u32(coord + 32).unwrap();
                    self.pending.extend(ch.encode_utf8(&mut [0; 4]).bytes());
                }
            }
            _ => {}
        }
    }
}

impl vt100::Callbacks for TerminalInput {
    fn unhandled_csi(
        &mut self,
        screen: &mut Screen,
        prefix: Option<u8>,
        extra: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        if extra.is_some() || self.pending.len() >= IO_CHUNK * IO_CHUNKS_PER_POLL {
            return;
        }
        let n = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (prefix, n, command) {
            (None, 0, 'c') => self.pending.extend(b"\x1b[?1;2c"),
            (Some(b'>'), 0, 'c') => self.pending.extend(b"\x1b[>0;0;0c"),
            (None, 5, 'n') => self.pending.extend(b"\x1b[0n"),
            (None | Some(b'?'), 6, 'n') => {
                let (row, col) = screen.cursor_position();
                let marker = if prefix.is_some() { "?" } else { "" };
                let col = col.saturating_add(1).min(screen.size().1.get());
                self.pending
                    .extend(format!("\x1b[{marker}{};{col}R", row + 1).bytes());
            }
            _ => {}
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
    parser: Parser<TerminalInput>,
    pub pane: ShellPane,
}

impl Shell {
    #[cfg(unix)]
    pub fn open(directory: &Path, content_size: (u16, u16)) -> io::Result<Self> {
        use std::os::unix::process::CommandExt;
        use std::process::Command;

        let (rows, cols) = dimensions(content_size);
        let pty = rustix_openpty::openpty(None, Some(&winsize(rows, cols)))?;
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
        Ok(Self {
            child: command.spawn()?,
            master,
            parser: Parser::new_with_callbacks(
                rows,
                cols,
                SCROLLBACK_ROWS,
                TerminalInput::default(),
            ),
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

    pub fn screen(&self) -> &Screen {
        self.parser.screen()
    }

    pub fn resize(&mut self, content_size: (u16, u16)) -> io::Result<()> {
        let (rows, cols) = dimensions(content_size);
        if self.screen().size() != (rows, cols) {
            #[cfg(unix)]
            termios::tcsetwinsize(&self.master, winsize(rows, cols))?;
            self.parser.set_size(rows, cols);
        }
        Ok(())
    }

    fn scroll_history(&mut self, delta: isize) {
        let top = self.screen().scrollback().saturating_add_signed(-delta);
        self.parser.screen_mut().set_scrollback(top);
    }

    pub fn wheel(&mut self, delta: isize, col: u16, row: u16, modifiers: KeyModifiers) {
        let screen = self.screen();
        if screen.scrollback() == 0 && screen.mouse_protocol_mode() != MouseProtocolMode::None {
            let encoding = screen.mouse_protocol_encoding();
            let button = if delta < 0 { 64 } else { 65 };
            let button = button
                | (u8::from(modifiers.contains(KeyModifiers::SHIFT)) << 2)
                | (u8::from(modifiers.contains(KeyModifiers::ALT)) << 3)
                | (u8::from(modifiers.contains(KeyModifiers::CONTROL)) << 4);
            self.parser
                .callbacks_mut()
                .report_wheel(encoding, button, col, row);
        } else if screen.alternate_screen() {
            // Pagers without mouse tracking scroll using their normal cursor keys.
            let key = if delta < 0 {
                KeyCode::Up
            } else {
                KeyCode::Down
            };
            let arrow = key_sequence(KeyEvent::from(key), screen.application_cursor());
            let pending = &mut self.parser.callbacks_mut().pending;
            for _ in 0..delta.unsigned_abs() {
                pending.extend(arrow.bytes());
            }
        } else {
            self.scroll_history(delta);
        }
    }

    pub fn key(&mut self, key: KeyEvent) {
        if key.modifiers == KeyModifiers::SHIFT && !self.screen().alternate_screen() {
            let page = self.screen().size().0.get() as isize;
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
        let keys = key_sequence(key, self.screen().application_cursor());
        if !keys.is_empty() {
            self.parser.screen_mut().set_scrollback(0);
            self.parser.callbacks_mut().pending.extend(keys.bytes());
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.parser.screen_mut().set_scrollback(0);
        let bracketed = self.screen().bracketed_paste();
        let input = &mut self.parser.callbacks_mut().pending;
        if bracketed {
            input.extend(b"\x1b[200~");
            input.extend(text.bytes());
            input.extend(b"\x1b[201~");
        } else {
            input.extend(text.replace("\r\n", "\n").replace('\n', "\r").bytes());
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
                    self.parser.process(&buf[..n]);
                    changed = true;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                #[cfg(unix)]
                Err(e) if e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => break,
                Err(e) => return Err(e),
            }
        }
        let status = self.child.try_wait()?;
        if status.is_none() {
            let pending = &mut self.parser.callbacks_mut().pending;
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
        let (rows, cols) = dimensions((1, 1));
        let mut parser = Parser::new(rows, cols, 0);
        parser.process("한글".as_bytes());
        assert_eq!(parser.screen().contents(), "글");
    }

    #[test]
    fn wheel_reports_respect_the_childs_coordinate_encoding() {
        let mut input = TerminalInput::default();
        input.report_wheel(MouseProtocolEncoding::Default, 64, 222, 0);
        input.report_wheel(MouseProtocolEncoding::Default, 64, 223, 0);
        assert_eq!(
            input.pending.drain(..).collect::<Vec<_>>(),
            b"\x1b[M\x60\xff!"
        );

        input.report_wheel(MouseProtocolEncoding::Utf8, 65, 222, 1);
        input.report_wheel(MouseProtocolEncoding::Utf8, 65, 2015, 1);
        assert_eq!(
            input.pending.drain(..).collect::<Vec<_>>(),
            "\x1b[Maÿ\"".as_bytes()
        );
    }
}
