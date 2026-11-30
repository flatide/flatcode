use crossterm::{clipboard::CopyToClipboard, queue};
use std::env;
use std::io::{self, Write};
use std::process::{Command, Stdio};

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

pub fn copy(out: &mut impl Write, text: &str) -> io::Result<()> {
    let has_env = |name| env::var_os(name).is_some_and(|v| !v.is_empty());
    let ssh = ["SSH_TTY", "SSH_CONNECTION", "SSH_CLIENT"]
        .into_iter()
        .any(has_env);
    if !ssh {
        #[cfg(target_os = "macos")]
        if copy_with("pbcopy", &[], text) {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        {
            if has_env("WAYLAND_DISPLAY")
                && copy_with("wl-copy", &["--type", "text/plain;charset=utf-8"], text)
            {
                return Ok(());
            }
            if has_env("DISPLAY")
                && (copy_with("xclip", &["-selection", "clipboard", "-in"], text)
                    || copy_with("xsel", &["--clipboard", "--input"], text))
            {
                return Ok(());
            }
        }
    }
    queue!(out, CopyToClipboard::to_clipboard_from(text))
}
