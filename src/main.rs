mod buffer;
mod clipboard;
mod diff;
mod editor;
mod execution;
mod file;
mod image_viewer;
mod language;
mod screen;
mod shell;
#[cfg(test)]
mod tests;

use crossterm::cursor::{SetCursorStyle, Show};
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::execute;
use crossterm::style::{Attribute, SetAttribute};
use crossterm::terminal::{
    self, DisableLineWrap, EnableLineWrap, EnterAlternateScreen, LeaveAlternateScreen,
};
use editor::{Editor, Mode};
use screen::MouseMode;
use std::env;
use std::ffi::OsString;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "flatcode — full-screen ProperTee editor
Usage: flatcode [--vi | --standard] [--split] [--] [FILE ...]
       flatcode [--vi | --standard] --diff [--] LEFT RIGHT

Open UTF-8 scripts in separate tabs, or start an untitled buffer. A new path is created on save.
Use --vi to start in vi normal mode, or --standard for direct text entry.
The default follows PROPERTEE2_EDIT_MODE (vi or vim selects vi).

Alt+? or F1 help (:help in vi mode)    F2 switch mode    F4 format
Tab complete    Ctrl+K check syntax
F7 run     F8 debug / continue    F9 toggle breakpoint
After a run, Esc edits with Output visible    Alt+O switches focus    F12 closes Output
Ctrl+F7 run / Ctrl+F8 debug with options and arguments   Up/Down recall history
Tab selects --show-shell, --result-only and -p JSON   Space toggles a checkbox
Ctrl+T open / hide terminal    Ctrl+G switch input between editor and terminal
Alt+Up/Down resizes the terminal
X11: drag, then right-click Copy. Alt+M switches to editor mouse controls.
With editor mouse: click to move the caret, drag to select and copy, wheel to scroll a pane.
In Output with editor mouse, Ctrl+click an image or drag its path and press Enter (m for a new window).
Ctrl+V paste from the system clipboard    Vi p/P paste from the editor register
Set FLATCODE_MOUSE=terminal or FLATCODE_MOUSE=editor to choose the startup behavior.
Ctrl+/ or Ctrl+7 toggles line comments on the selection or current line
Ctrl+O browse files (Tab marks files)    Ctrl+S save    Ctrl+F find    Ctrl+Q quit
Alt+Left/Right switch tabs    Ctrl+N new tab    Ctrl+W close tab
Ctrl+\\ split / unsplit current file    Ctrl+L switch pane
Ctrl+D compare files side by side    n/N next/previous change    Esc return";

enum Files {
    Tabs { paths: Vec<PathBuf>, split: bool },
    Diff([PathBuf; 2]),
}

enum Args {
    Edit(Mode, Files),
    Help,
    Version,
}

fn args(values: impl Iterator<Item = OsString>) -> Result<Args, String> {
    let mut mode = match std::env::var("PROPERTEE2_EDIT_MODE") {
        Ok(style) if matches!(style.trim().to_ascii_lowercase().as_str(), "vi" | "vim") => {
            Mode::ViNormal
        }
        _ => Mode::Standard,
    };
    let mut paths = Vec::new();
    let mut options = true;
    let mut diff = false;
    let mut split = false;
    for arg in values {
        if options {
            match arg.to_str() {
                Some("--") => {
                    options = false;
                    continue;
                }
                Some("--vi") => {
                    mode = Mode::ViNormal;
                    continue;
                }
                Some("--standard") => {
                    mode = Mode::Standard;
                    continue;
                }
                Some("--diff") => {
                    diff = true;
                    continue;
                }
                Some("--split") => {
                    split = true;
                    continue;
                }
                Some("--help" | "-h") => return Ok(Args::Help),
                Some("--version" | "-V") => return Ok(Args::Version),
                Some(s) if s.starts_with('-') => return Err(format!("unknown option {s}")),
                _ => {}
            }
        }
        paths.push(PathBuf::from(arg));
    }
    let files = if diff && split {
        return Err("choose one of --split and --diff".into());
    } else if diff {
        Files::Diff(
            paths
                .try_into()
                .map_err(|_| "--diff requires two file paths")?,
        )
    } else {
        Files::Tabs { paths, split }
    };
    Ok(Args::Edit(mode, files))
}

struct Terminal;

fn preferred_mouse() -> MouseMode {
    if let Ok(value) = env::var("FLATCODE_MOUSE") {
        match value.trim().to_ascii_lowercase().as_str() {
            "terminal" => return MouseMode::Terminal,
            "editor" => return MouseMode::Editor,
            _ => {}
        }
    }
    let present = |name| env::var_os(name).is_some_and(|v| !v.is_empty());
    let x11 = match env::var("XDG_SESSION_TYPE").as_deref() {
        Ok("x11") => true,
        Ok("wayland") => false,
        _ => {
            // macOS GUI applications may inherit DISPLAY from XQuartz even in Terminal.app.
            let ssh = ["SSH_TTY", "SSH_CONNECTION", "SSH_CLIENT"]
                .into_iter()
                .any(present);
            present("DISPLAY")
                && (ssh
                    || !present("WAYLAND_DISPLAY")
                        && (cfg!(target_os = "linux") || present("WINDOWID")))
        }
    };
    if x11 {
        MouseMode::Terminal
    } else {
        MouseMode::Editor
    }
}

fn set_mouse(out: &mut impl Write, mode: MouseMode) -> io::Result<()> {
    match mode {
        MouseMode::Terminal => execute!(out, DisableMouseCapture),
        MouseMode::Editor => execute!(out, EnableMouseCapture),
    }
}

impl Terminal {
    fn enter(mouse: MouseMode) -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        let mut out = io::stdout().lock();
        execute!(
            out,
            EnterAlternateScreen,
            DisableLineWrap,
            EnableBracketedPaste
        )?;
        set_mouse(&mut out, mouse)?;
        Ok(guard)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            SetAttribute(Attribute::Reset),
            SetCursorStyle::DefaultUserShape,
            Show,
            DisableMouseCapture,
            DisableBracketedPaste,
            EnableLineWrap,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

fn run(mode: Mode, files: Files) -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other(
            "interactive editing requires a terminal on stdin and stdout",
        ));
    }
    let mut editor = match files {
        Files::Tabs { paths, split } => {
            let mut editor = Editor::from_paths(mode, paths)?;
            editor.set_split(split);
            editor
        }
        Files::Diff(paths) => Editor::from_diff_paths(mode, paths)?,
    };
    let mouse = preferred_mouse();
    let _terminal = Terminal::enter(mouse)?;
    let mut output = BufWriter::new(io::stdout().lock());
    let mut view = screen::View::new(mouse);
    let colors = std::env::var_os("NO_COLOR").is_none_or(|s| s.is_empty());
    let mut size = (0, 0);
    let mut redraw = true;
    while !editor.quit {
        let shell_update = editor.poll_shell();
        let update = editor.poll_execution() || shell_update;
        // A mouse release can arrive in the same poll as a resize notification.
        let current_size = terminal::size()?;
        if redraw || (!view.selection_paused() && update) || current_size != size {
            size = current_size;
            editor.resize(size);
            view.draw(&mut output, &mut editor, size, colors)?;
        }
        if let Some(timeout) = editor.poll_interval() {
            if !event::poll(timeout)? {
                redraw = false;
                continue;
            }
        }
        redraw = match view.handle(&mut editor, event::read()?, size) {
            screen::Update::None => false,
            screen::Update::Redraw => true,
            screen::Update::Mouse(mode) => {
                set_mouse(&mut output, mode)?;
                true
            }
            screen::Update::Copy { text, pane, image } => {
                editor.copy_output_text(text, pane, image);
                true
            }
            screen::Update::OpenImage(path) => {
                if let Some(run) = editor.execution.as_mut() {
                    editor.message = run.images.open(path, false);
                }
                true
            }
        };
        if let Some(text) = editor.take_system_copy() {
            let destination = clipboard::copy(&mut output, &text)?;
            editor.message.push_str(destination);
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    if std::env::args_os().skip(1).eq([clipboard::READ_ARG]) {
        return if clipboard::read_desktop()
            .and_then(|s| io::stdout().lock().write_all(s.as_bytes()))
            .is_ok()
        {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if std::env::args_os().skip(1).eq([clipboard::x11::OWNER_ARG]) {
        return if clipboard::x11::serve().is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    match args(std::env::args_os().skip(1)) {
        Ok(Args::Help) => println!("{HELP}"),
        Ok(Args::Version) => println!(
            "flatcode {}\nProperTee Rust {} (spec {})",
            env!("CARGO_PKG_VERSION"),
            propertee_core::VERSION,
            propertee_core::SPEC_VERSION
        ),
        Ok(Args::Edit(mode, files)) => {
            if let Err(e) = run(mode, files) {
                eprintln!("flatcode: {e}");
                return ExitCode::FAILURE;
            }
        }
        Err(e) => {
            eprintln!("flatcode: {e}\n{HELP}");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
