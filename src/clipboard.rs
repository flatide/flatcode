use crossterm::{clipboard::CopyToClipboard, queue};
use std::env;
use std::io::{self, Write};
use std::ops::Range;
use std::process::{Command, Stdio};
use vte::{Parser, Perform};

pub mod x11;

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

fn copy_with(program: &str, args: &[&str], text: &str) -> bool {
    let mut command = Command::new(program);
    #[cfg(target_os = "macos")]
    command.env("LC_ALL", "en_US.UTF-8");
    let Ok(mut child) = command
        .args(args)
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

pub fn copy(out: &mut impl Write, text: &str) -> io::Result<&'static str> {
    let has_env = |name| env::var_os(name).is_some_and(|v| !v.is_empty());
    let ssh = ["SSH_TTY", "SSH_CONNECTION", "SSH_CLIENT"]
        .into_iter()
        .any(has_env);
    let x11 = has_env("DISPLAY");
    if !ssh {
        #[cfg(target_os = "macos")]
        if copy_with("pbcopy", &[], text) {
            return Ok(" (macOS clipboard)");
        }
        #[cfg(target_os = "linux")]
        if has_env("WAYLAND_DISPLAY")
            && !(x11 && env::var("XDG_SESSION_TYPE").as_deref() == Ok("x11"))
            && copy_with("wl-copy", &["--type", "text/plain;charset=utf-8"], text)
        {
            return Ok(" (Wayland clipboard)");
        }
    }
    // ETX and SSH can supply a working X display even when SSH_TTY is set.
    if x11
        && (x11::copy(text).is_ok()
            || copy_with("xclip", &["-selection", "clipboard", "-in"], text)
            || copy_with("xsel", &["--clipboard", "--input"], text))
    {
        return Ok(" (X11 clipboard)");
    }
    queue!(out, CopyToClipboard::to_clipboard_from(text))?;
    Ok(if x11 {
        " in Flatcode (OSC 52 requested, check DISPLAY and XAUTHORITY)"
    } else {
        " in Flatcode (OSC 52 requested)"
    })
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
