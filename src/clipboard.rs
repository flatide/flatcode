use crossterm::{clipboard::CopyToClipboard, queue};
#[cfg(unix)]
use rustix::process::{kill_process_group, Pid, Signal};
use std::env;
use std::io::{self, Write};
use std::ops::Range;
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::{net::UnixStream, process::CommandExt};
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::time::Duration;
use vte::{Parser, Perform};

#[cfg(windows)]
mod windows;
#[cfg(unix)]
pub mod x11;

#[cfg(unix)]
pub const READ_ARG: &str = "--read-system-clipboard";

struct PlainText(String);

impl Perform for PlainText {
    fn print(&mut self, ch: char) {
        if !ch.is_control() {
            self.0.push(ch);
        }
    }

    fn execute(&mut self, byte: u8) {
        if matches!(byte, b'\t' | b'\r' | b'\n') {
            self.0.push(char::from(byte));
        }
    }
}

fn is_c1(ch: char) -> bool {
    matches!(ch, '\u{80}'..='\u{9f}')
}

fn parse_source(parser: &mut Parser, sink: &mut impl Perform, source: &str) {
    let bytes = source.as_bytes();
    let mut start = 0;
    // Source files are UTF-8. Feed C1 controls to VTE in their ESC-prefixed form.
    for (at, ch) in source.char_indices().filter(|&(_, ch)| is_c1(ch)) {
        parser.advance(sink, &bytes[start..at]);
        parser.advance(sink, &[0x1b, ch as u8 - 0x40]);
        start = at + ch.len_utf8();
    }
    parser.advance(sink, &bytes[start..]);
}

pub fn source_text(source: &str, range: Range<usize>) -> String {
    struct Discard;
    impl Perform for Discard {}

    let mut parser = Parser::new();
    let prefix = &source[..range.start];
    // A selection can begin inside a color sequence, hyperlink, or terminal command.
    if let Some(escape) = prefix.rfind(|ch| ch == '\x1b' || is_c1(ch)) {
        parse_source(&mut parser, &mut Discard, &prefix[escape..]);
    }
    let mut text = PlainText(String::with_capacity(range.len()));
    parse_source(&mut parser, &mut text, &source[range]);
    text.0
}

#[cfg(unix)]
fn clipboard_command(program: &str, args: &[&str]) -> Command {
    let mut command = Command::new(program);
    command.args(args);
    #[cfg(target_os = "macos")]
    command.env("LC_ALL", "en_US.UTF-8");
    command
}

#[cfg(unix)]
fn copy_with(program: &str, args: &[&str], text: &str) -> bool {
    let Ok(mut child) = clipboard_command(program, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let written = child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .is_ok();
    child.wait().is_ok_and(|s| s.success()) && written
}

fn has_env(name: &str) -> bool {
    env::var_os(name).is_some_and(|v| !v.is_empty())
}

fn local_session() -> bool {
    !["SSH_TTY", "SSH_CONNECTION", "SSH_CLIENT"]
        .into_iter()
        .any(has_env)
}

#[cfg(target_os = "linux")]
fn use_wayland() -> bool {
    has_env("WAYLAND_DISPLAY")
        && !(has_env("DISPLAY") && env::var("XDG_SESSION_TYPE").as_deref() == Ok("x11"))
}

pub fn copy(out: &mut impl Write, text: &str) -> io::Result<&'static str> {
    let x11 = cfg!(unix) && has_env("DISPLAY");
    if local_session() {
        #[cfg(windows)]
        if windows::copy(text).is_ok() {
            return Ok(" (Windows clipboard)");
        }
        #[cfg(target_os = "macos")]
        if copy_with("pbcopy", &[], text) {
            return Ok(" (macOS clipboard)");
        }
        #[cfg(target_os = "linux")]
        if use_wayland() && copy_with("wl-copy", &["--type", "text/plain;charset=utf-8"], text) {
            return Ok(" (Wayland clipboard)");
        }
    }
    // ETX and SSH can supply a working X display even when SSH_TTY is set.
    #[cfg(unix)]
    if x11
        && (x11::copy(text).is_ok()
            || copy_with("xclip", &["-selection", "clipboard", "-in"], text)
            || copy_with("xsel", &["--clipboard", "--input"], text))
    {
        return Ok(" (X11 clipboard)");
    }
    if let Err(err) = queue!(out, CopyToClipboard::to_clipboard_from(text)) {
        if err.kind() == io::ErrorKind::Unsupported {
            return Ok(" in Flatcode (system clipboard unavailable)");
        }
        return Err(err);
    }
    Ok(if x11 {
        " in Flatcode (OSC 52 requested, check DISPLAY and XAUTHORITY)"
    } else {
        " in Flatcode (OSC 52 requested)"
    })
}

#[cfg(unix)]
fn read_with(program: &str, args: &[&str]) -> io::Result<String> {
    let output = clipboard_command(program, args)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        #[cfg(target_os = "linux")]
        if program == "wl-paste" {
            let error = String::from_utf8_lossy(&output.stderr);
            if error.contains("Nothing is copied")
                || error.contains("not available as requested type")
            {
                return Ok(String::new());
            }
        }
        return Err(io::Error::other("clipboard helper failed"));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

#[cfg(unix)]
pub fn read_desktop() -> io::Result<String> {
    if local_session() {
        #[cfg(target_os = "macos")]
        if let Ok(text) = read_with("pbpaste", &["-Prefer", "txt"]) {
            return Ok(text);
        }
        #[cfg(target_os = "linux")]
        if use_wayland() {
            if let Ok(text) = read_with("wl-paste", &["--no-newline", "--type", "text"]) {
                return Ok(text);
            }
        }
    }
    if has_env("DISPLAY") {
        if let Ok(text) = x11::read() {
            return Ok(text);
        }
        return read_with("xclip", &["-selection", "clipboard", "-out"])
            .or_else(|_| read_with("xsel", &["--clipboard", "--output"]));
    }
    Err(io::ErrorKind::NotConnected.into())
}

// An X11 owner or desktop helper may stop responding. Keep the whole request
// in a process group so even a stalled display connection can be cancelled.
#[cfg(unix)]
pub fn read() -> io::Result<String> {
    if !local_session() && !has_env("DISPLAY") {
        return Err(io::ErrorKind::NotConnected.into());
    }
    let (reader, writer) = UnixStream::pair()?;
    reader.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut child = Command::new(env::current_exe()?)
        .arg(READ_ARG)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(writer))
        .stderr(Stdio::null())
        .spawn()?;
    let text = io::read_to_string(reader).inspect_err(|_| {
        if kill_process_group(Pid::from_child(&child), Signal::KILL).is_err() {
            let _ = child.kill();
        }
    });
    let status = child.wait()?;
    let text = text?;
    if status.success() {
        Ok(text)
    } else {
        Err(io::ErrorKind::NotConnected.into())
    }
}

#[cfg(windows)]
pub fn read() -> io::Result<String> {
    if !local_session() {
        return Err(io::ErrorKind::NotConnected.into());
    }
    // Another application may have deferred rendering its clipboard data.
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let _ = sender.send(windows::read());
    })?;
    receiver
        .recv_timeout(Duration::from_secs(3))
        .map_err(|_| io::ErrorKind::TimedOut)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_copy_keeps_whitespace_and_printable_code() {
        let source = concat!(
            "\x1b[1;38;2;1;2;3m한e\u{301}👩‍💻\x1b[0m\t\r\n",
            "\u{9b}2J\x1b[H",                   // clear and move the cursor
            "\x1b]0;title\x07\x1bPqdata\x1b\\", // OSC and DCS
            "\u{9d}8;;url\u{9c}link\u{9d}8;;\u{9c}",
            "\x07\x00\x7f\r",
            r#"PRINT("\x1b[31m")"#,
        );
        assert_eq!(
            source_text(source, 0..source.len()),
            "한e\u{301}👩‍💻\t\r\nlink\rPRINT(\"\\x1b[31m\")"
        );
    }

    #[test]
    fn selection_boundaries_inside_escapes_omit_their_payloads() {
        let source = "before\x1b]8;;url\x1b\\label\x1b[31mafter";
        let start = source.find("url").unwrap();
        let end = source.find("31m").unwrap() + 1;
        assert_eq!(source_text(source, start..end), "label");
        assert_eq!(source_text(source, start..start + 2), "");
    }
}
