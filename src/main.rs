mod buffer;
mod clipboard;
mod diff;
mod editor;
mod execution;
mod file;
mod image_viewer;
mod language;
mod output_path;
mod process;
mod resolver;
mod runtime;
mod screen;
mod shell;
#[cfg(test)]
mod tests;

use crossterm::cursor::{SetCursorStyle, Show};
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode};
#[cfg(unix)]
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::execute;
use crossterm::style::{Attribute, SetAttribute};
use crossterm::terminal::{
    self, DisableLineWrap, EnableLineWrap, EnterAlternateScreen, LeaveAlternateScreen,
};
use editor::{Editor, Mode, Repaint};
use std::ffi::OsString;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

const LICENSES: &str = concat!(
    include_str!("../LICENSE"),
    "\n",
    include_str!("../dist/THIRD-PARTY-NOTICES")
);

const HELP: &str = concat!(
    "flatcode ",
    env!("CARGO_PKG_VERSION"),
    " — full-screen ProperTee editor
Usage: flatcode [--runtime PROGRAM | --bundled] [--vi | --standard] [--no-session] [--split] [--] [FILE ...]
       flatcode [--runtime PROGRAM | --bundled] [--vi | --standard] --diff [--] LEFT RIGHT
       flatcode --version     Show editor and ProperTee versions (also -V)
       flatcode --licenses    Show copyright and third-party license texts

With no files, restore tabs, splits, cursor positions and view settings. Explicit paths open by themselves.
Use --no-session to skip restoring and saving the session. A new path is created on save.
Use --split a.tee b.tee [c.tee ...] to edit files side by side, or --split a.tee for two views.
Use --vi to start in vi normal mode, or --standard for direct text entry.
ProperTee runtime: --runtime PROGRAM, then FLATCODE_RUNTIME, then propertee2 in PATH.
Use --bundled to select the built-in engine. Ctrl+K uses runtime --check when supported.
For ProperTee, Flatcode uses --lsp when available. FLATCODE_PROPERTEE_LSP overrides
the server command. Set it to an empty string to disable the language server.
Python (.py) uses python on Windows and python3 on Unix. Bash (.sh/.bash), tcsh
(.tcsh/.tsh) and csh (.csh) use bash, tcsh and csh on PATH. Override with
FLATCODE_PYTHON, FLATCODE_BASH, FLATCODE_TCSH and FLATCODE_CSH.
F8 uses debugpy for Python. Shell debugging uses Python 3 on Unix and an external
DAP adapter on Windows (FLATCODE_BASH_DAP, FLATCODE_TCSH_DAP or FLATCODE_CSH_DAP).
F4 uses Ruff for Python and shfmt for Bash.
The default follows PROPERTEE2_EDIT_MODE (vi or vim selects vi).

Alt+? or F1 help (:help in vi mode)    F2 switch mode    F4 format
Tab complete    Ctrl+K check syntax
F7 run     F8 debug / continue    F9 toggle breakpoint
While paused or after a successful ProperTee run, e opens Evaluate    Enter submit    Esc back
During or after Run, Esc returns to the editor and Alt+O switches Output focus
F12 stops a run or debugger, then closes Output when pressed after it has ended
Ctrl+F7 run / Ctrl+F8 debug with options and arguments   Up/Down recall history
Tab selects --show-shell, --result-only and -p JSON   Space toggles a checkbox
Click Output, Terminal or Variables to switch bottom tabs    Ctrl+T toggle terminal
Ctrl+G switch input between editor and terminal    Tab switch Output / Variables
Double-click the Variables tab or title to move it between the bottom and right
Drag the tab bar or press Alt+Up/Down to resize the bottom pane    Drag text to copy
Drag a vertical divider to resize split files, views or Variables (Alt+Shift+Left/Right)
Mouse wheel scrolls the pane under the pointer
In Output, double-click a path to open text in Flatcode or an image in flateyes
For images, you can also drag the path and press Enter (m for a new window)
In the editor, click to move the caret, drag to select, and press Ctrl+C to copy
After dragging, Shift+click or Ctrl+Alt+click moves the selection endpoint
Double-click to select a word made of letters, digits and underscores
ProperTee: Alt+G go to definition    Alt+H or hover over a name for help    Esc dismiss
Ctrl+click or Alt+click (Option on Mac) to go to a definition or open an Output path
Ctrl+V paste in the editor or terminal    Vi p/P paste from the editor register
Alt+M let the terminal select text for right-click Copy    Esc resume editing
Ctrl+/ or Ctrl+7 toggles line comments on the selection or current line
Ctrl+O browse files (Tab, Ctrl+click or Alt+click marks files)    Ctrl+S save    Ctrl+F find    Ctrl+Q quit
Alt+Left/Right switch tabs    Ctrl+N new tab    Ctrl+W close tab
Drag file tabs to reorder them. Double-click to split files or return to tabs (Ctrl+P)
Click the file type in the status bar to choose a language for this tab before saving
Ctrl+E or click the encoding to change how the tab will be saved (vi :encoding)
Press r in the encoding menu to decode the original bytes again before editing
In plain text, F4 and Ctrl+K ask for a file type first (1 ProperTee, 2 JSON)
Alt+N toggle line numbers (default on)    Alt+W toggle editor line wrap (default off)
Ctrl+P split files / return to tabs    Ctrl+\\ split current file    Ctrl+L next pane
Ctrl+D compare files side by side    n/N next/previous change    Esc return"
);

enum Files {
    Tabs { paths: Vec<PathBuf>, split: bool },
    Diff([PathBuf; 2]),
}

use runtime::Selection;

enum Args {
    Edit {
        mode: Mode,
        files: Files,
        runtime: Selection,
        session: bool,
    },
    Help,
    Licenses,
    Version(Selection),
}

fn args(mut values: impl Iterator<Item = OsString>) -> Result<Args, String> {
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
    let mut session = true;
    let mut runtime = Selection::Auto;
    let mut version = false;
    while let Some(arg) = values.next() {
        if options {
            match arg.to_str() {
                Some("--") => {
                    options = false;
                    continue;
                }
                Some("--bundled") => {
                    runtime = Selection::Bundled;
                    continue;
                }
                Some("--runtime") => {
                    runtime = Selection::Program(PathBuf::from(
                        values
                            .next()
                            .filter(|v| !v.is_empty())
                            .ok_or("--runtime requires an executable path or name")?,
                    ));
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
                Some("--no-session") => {
                    session = false;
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
                Some("--licenses") => return Ok(Args::Licenses),
                Some("--version" | "-V") => {
                    version = true;
                    continue;
                }
                Some(s) if s.starts_with('-') => return Err(format!("unknown option {s}")),
                _ => {}
            }
        }
        paths.push(PathBuf::from(arg));
    }
    if version {
        return Ok(Args::Version(runtime));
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
    Ok(Args::Edit {
        mode,
        files,
        runtime,
        session,
    })
}

struct Terminal;

impl Terminal {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            DisableLineWrap,
            EnableMouseCapture
        )?;
        // Crossterm reads Win32 input records, not bracketed-paste sequences.
        #[cfg(unix)]
        execute!(io::stdout(), EnableBracketedPaste)?;
        Ok(guard)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        let _ = execute!(
            io::stdout(),
            SetAttribute(Attribute::Reset),
            SetCursorStyle::DefaultUserShape,
            Show,
            DisableMouseCapture,
            EnableLineWrap,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

fn run(mode: Mode, files: Files, runtime: Option<PathBuf>, session: bool) -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other(
            "interactive editing requires a terminal on stdin and stdout",
        ));
    }
    let state = file::state_directory().filter(|_| session);
    let mut editor = match files {
        Files::Tabs { paths, split } => {
            let mut editor = if let Some(dir) = state.as_deref().filter(|_| paths.is_empty()) {
                Editor::from_session(mode, dir).unwrap_or_else(|err| {
                    let mut editor = Editor::new(file::ScriptFile::default(), mode);
                    editor.message = format!("Could not restore tabs: {err}");
                    editor
                })
            } else {
                Editor::from_paths(mode, paths)?
            };
            if split {
                editor.diff = None;
                editor.split_open_files();
            }
            editor
        }
        Files::Diff(paths) => Editor::from_diff_paths(mode, paths)?,
    };
    editor.runtime = runtime;
    let terminal = Terminal::enter()?;
    let mut output = BufWriter::new(io::stdout().lock());
    let mut view = screen::View::default();
    let colors = std::env::var_os("NO_COLOR").is_none_or(|s| s.is_empty());
    let mut size = (0, 0);
    let mut repaint = Repaint::All;
    let mut pending = None;
    let mut incremental = false;
    let mut typing = Vec::new();
    while !editor.quit {
        let shell_update = editor.poll_shell();
        let execution_update = editor.poll_execution();
        // A mouse release can arrive in the same poll as a resize notification.
        let current_size = terminal::size()?;
        let now = Instant::now();
        let scrolled = current_size == size && view.tick_selection(&mut editor, size, now);
        let hover = current_size == size && view.tick_hover(&mut editor, now);
        let refresh = scrolled
            || hover
            || current_size != size
            || (!view.terminal_selection && execution_update);
        if refresh || repaint == Repaint::All {
            size = current_size;
            editor.resize(size);
            view.draw_frame(
                &mut output,
                &mut editor,
                size,
                colors,
                incremental && !refresh && !shell_update,
            )?;
        } else if !view.terminal_selection && (shell_update || repaint == Repaint::Shell) {
            view.draw_shell_update(&mut output, &mut editor, size, colors)?;
        }
        let mut input = if let Some(event) = pending.take() {
            event
        } else {
            if let Some(timeout) = view.poll_interval(editor.poll_interval()) {
                if !event::poll(timeout)? {
                    repaint = Repaint::None;
                    continue;
                }
            }
            event::read()?
        };
        // Unix terminals usually report held keys as ordinary presses. Handle
        // every press, but only paint once for a short run already in the queue.
        let repeat = view.repeat_key(&editor, &input);
        incremental = repeat.is_some();
        let mut update = view.handle(&mut editor, input, size);
        if let Some(key) = repeat {
            // A slow first parse on a large file should not consume the budget
            // for reading the remaining characters already waiting in the PTY.
            let start = Instant::now();
            for _ in 1..64 {
                if !matches!(update, screen::Update::Redraw)
                    || editor.quit
                    || start.elapsed() >= Duration::from_millis(5)
                    || !event::poll(Duration::ZERO)?
                {
                    break;
                }
                input = event::read()?;
                if view.repeat_key(&editor, &input) != Some(key) {
                    pending = Some(input);
                    break;
                }
                if key.typing() {
                    let Event::Key(k) = input else { unreachable!() };
                    typing.push(k);
                    // Refresh call hints before advancing into the next argument.
                    if matches!(k.code, KeyCode::Char('(' | ')' | ',')) {
                        break;
                    }
                    continue;
                }
                view.follow_source(&mut editor, size);
                update = view.handle(&mut editor, input, size);
            }
            if !typing.is_empty() {
                editor.type_ahead(&typing);
                typing.clear();
            }
        }
        repaint = match update {
            screen::Update::None => Repaint::None,
            screen::Update::Shell => Repaint::Shell,
            screen::Update::Redraw => Repaint::All,
            screen::Update::TerminalSelection(active) => {
                if active {
                    execute!(output, DisableMouseCapture)?;
                } else {
                    execute!(output, EnableMouseCapture)?;
                }
                Repaint::All
            }
            screen::Update::Copy { text, pane, image } => {
                editor.copy_output_text(text, pane, image);
                Repaint::All
            }
            screen::Update::OpenImage(path) => {
                if let Some(run) = editor.current_execution_mut() {
                    editor.message = run.images.open(path, false);
                }
                Repaint::All
            }
        };
        if let Some(text) = editor.take_system_copy() {
            let destination = clipboard::copy(&mut output, &text)?;
            editor.message.push_str(destination);
        }
    }
    drop(terminal);
    if let Some(dir) = state {
        if let Err(err) = editor.save_session(&dir) {
            eprintln!("flatcode: could not save tabs: {err}");
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    #[cfg(unix)]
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
    #[cfg(unix)]
    if std::env::args_os().skip(1).eq([clipboard::x11::OWNER_ARG]) {
        return if clipboard::x11::serve().is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    match args(std::env::args_os().skip(1)) {
        Ok(Args::Help) => println!("{HELP}"),
        Ok(Args::Licenses) => {
            if let Err(error) = io::stdout().lock().write_all(LICENSES.as_bytes()) {
                if error.kind() != io::ErrorKind::BrokenPipe {
                    eprintln!("flatcode: {error}");
                    return ExitCode::FAILURE;
                }
            }
        }
        Ok(Args::Version(runtime)) => {
            println!(
                "flatcode {}\nBundled ProperTee Rust {} (spec {})",
                env!("CARGO_PKG_VERSION"),
                propertee_core::VERSION,
                propertee_core::SPEC_VERSION
            );
            if let Some(path) = runtime.resolve() {
                println!("External runtime: {}", path.display());
                match std::process::Command::new(path).arg("--version").status() {
                    Ok(status) if status.success() => {}
                    Ok(status) => {
                        eprintln!("Runtime version query failed ({status})");
                        return ExitCode::FAILURE;
                    }
                    Err(e) => {
                        eprintln!("Runtime version query failed: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            }
        }
        Ok(Args::Edit {
            mode,
            files,
            runtime,
            session,
        }) => {
            let runtime = runtime.resolve();
            if let Err(e) = run(mode, files, runtime, session) {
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
