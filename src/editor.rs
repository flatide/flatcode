use crate::buffer::{Buffer, LineComment, TAB_STOP};
use crate::execution::{self, Execution, Kind, Tab};
use crate::file::ScriptFile;
use crate::language::{self, Completion, Syntax};
use crate::shell::{self, Shell, ShellPane};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use propertee_core::interp::DebugCommand;
use std::borrow::Cow;
use std::mem;
use std::ops::Range;
use std::path::{Path, PathBuf};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Standard,
    ViNormal,
    ViInsert,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "EDIT",
            Self::ViNormal => "VI NORMAL",
            Self::ViInsert => "VI INSERT",
        }
    }
}

pub enum Action {
    Open(PathBuf),
    Quit,
}

pub enum PromptKind {
    Open,
    SaveAs(Option<Action>),
    Find,
    ReplaceFind,
    ReplaceWith(String),
    Command,
}

pub struct Input {
    pub kind: PromptKind,
    pub value: String,
    pub cursor: usize,
}

impl Input {
    pub fn label(&self) -> &'static str {
        match self.kind {
            PromptKind::Open => "Open: ",
            PromptKind::SaveAs(_) => "Save as: ",
            PromptKind::Find => "Find: ",
            PromptKind::ReplaceFind => "Replace all - find: ",
            PromptKind::ReplaceWith(_) => "Replace all - with: ",
            PromptKind::Command => ":",
        }
    }

    fn insert(&mut self, value: &str) {
        let value: String = value.chars().filter(|c| !c.is_control()).collect();
        self.value.insert_str(self.cursor, &value);
        self.cursor += value.len();
    }

    fn edit(&mut self, key: KeyEvent) {
        let left = self.cursor
            - self.value[..self.cursor]
                .graphemes(true)
                .next_back()
                .map_or(0, str::len);
        let right = self.cursor
            + self.value[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len);
        match key.code {
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.value.len(),
            KeyCode::Left => self.cursor = left,
            KeyCode::Right => self.cursor = right,
            KeyCode::Backspace => {
                self.value.replace_range(left..self.cursor, "");
                self.cursor = left;
            }
            KeyCode::Delete => self.value.replace_range(self.cursor..right, ""),
            KeyCode::Char(c) if printable(key) => self.insert(&c.to_string()),
            _ => {}
        }
    }
}

pub enum Panel {
    Editing,
    Help,
    Prompt(Input),
    Confirm(Action),
    Execution(Box<Execution>),
}

enum Clipboard {
    Text(String),
    Lines { text: String, separator: String },
    TerminalOutput(String),
}

#[derive(Default)]
struct ViPrefix {
    digits: usize,
    // The operator and the count entered before it. Zero means no count.
    operator: Option<(char, usize)>,
}

impl ViPrefix {
    fn push(&mut self, c: char) -> bool {
        if c.is_ascii_digit()
            && (c != '0' || self.digits > 0)
            && !matches!(self.operator, Some(('g', _)))
        {
            self.digits = self
                .digits
                .saturating_mul(10)
                .saturating_add(c as usize - '0' as usize);
        } else if self.operator.is_none() && matches!(c, 'd' | 'y' | 'g') {
            self.operator = Some((c, mem::take(&mut self.digits)));
        } else {
            return false;
        }
        true
    }

    fn count(&self) -> Option<usize> {
        let before = self.operator.map_or(0, |(_, n)| n);
        (self.digits != 0 || before != 0).then(|| self.digits.max(1).saturating_mul(before.max(1)))
    }
}

impl std::fmt::Display for ViPrefix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some((operator, before)) = self.operator {
            if before > 0 {
                write!(f, "{before}")?;
            }
            write!(f, "{operator}")?;
        }
        if self.digits > 0 {
            write!(f, "{}", self.digits)?;
        }
        Ok(())
    }
}

pub struct Editor {
    pub buffer: Buffer,
    pub file: ScriptFile,
    pub syntax: Syntax,
    pub mode: Mode,
    pub panel: Panel,
    pub shell: Option<Shell>,
    pub completion: Option<Completion>,
    pub message: String,
    pub found: Option<Range<usize>>,
    pub quit: bool,
    search: String,
    clipboard: Clipboard,
    vi_prefix: ViPrefix,
    size: (u16, u16),
    preferred_shell_rows: Option<usize>,
}

fn printable(key: KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        && matches!(key.code, KeyCode::Char(c) if !c.is_control())
}

fn wrapped_match(
    mut count: usize,
    from_cursor: impl Iterator<Item = usize>,
    mut all: impl Iterator<Item = usize> + Clone,
) -> Option<usize> {
    for at in from_cursor {
        if count == 1 {
            return Some(at);
        }
        count -= 1;
    }
    let mut period = 0;
    for at in all.clone() {
        if count == 1 {
            return Some(at);
        }
        count -= 1;
        period += 1;
    }
    if period == 0 {
        None
    } else {
        all.nth((count - 1) % period)
    }
}

impl Editor {
    pub fn new(file: ScriptFile, mode: Mode) -> Self {
        let buffer = Buffer::new(file.original.clone().unwrap_or_default());
        Self {
            syntax: Syntax::new(buffer.text()),
            buffer,
            file,
            mode,
            panel: Panel::Editing,
            shell: None,
            completion: None,
            message: String::new(),
            found: None,
            quit: false,
            search: String::new(),
            clipboard: Clipboard::Text(String::new()),
            vi_prefix: ViPrefix::default(),
            size: (80, 24),
            preferred_shell_rows: None,
        }
    }

    pub fn handle(&mut self, event: Event, page: usize) {
        if let Event::Resize(width, height) = event {
            self.resize((width, height));
            return;
        }
        if let Event::Key(k) = event {
            if k.kind != KeyEventKind::Release
                && matches!(self.panel, Panel::Editing | Panel::Execution(_))
            {
                match (k.modifiers, k.code) {
                    (KeyModifiers::CONTROL, KeyCode::Char('t')) => {
                        self.toggle_shell();
                        return;
                    }
                    (KeyModifiers::CONTROL, KeyCode::Char('g'))
                        if self.visible_shell().is_some() =>
                    {
                        self.focus_shell(!self.shell_focused());
                        return;
                    }
                    (KeyModifiers::ALT, KeyCode::Up | KeyCode::Down)
                        if self.visible_shell().is_some() =>
                    {
                        let rows = self.shell_height(self.size.1);
                        let delta = if k.code == KeyCode::Up { 1 } else { -1 };
                        self.set_shell_height(rows.saturating_add_signed(delta));
                        return;
                    }
                    _ => {}
                }
            }
        }
        if let Some(shell) = self.shell.as_mut().filter(|s| s.pane == ShellPane::Focused) {
            match event {
                Event::Key(k) if k.kind != KeyEventKind::Release => shell.key(k),
                Event::Paste(s) => shell.paste(&s),
                _ => {}
            }
            return;
        }
        let revision = self.buffer.revision;
        match event {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.key(k, page),
            Event::Paste(text) => {
                self.buffer.end_typing();
                self.vi_prefix = ViPrefix::default();
                self.completion = None;
                match &mut self.panel {
                    Panel::Editing if self.mode == Mode::ViNormal => self.message.clear(),
                    Panel::Prompt(input) => input.insert(&text),
                    Panel::Editing => {
                        self.message.clear();
                        let text = text.replace("\r\n", "\n").replace('\r', "\n");
                        self.buffer
                            .insert(&text.replace('\n', self.buffer.newline()));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        if self.buffer.revision != revision {
            self.syntax.refresh(self.buffer.text());
            self.found = None;
        }
        if self.mode == Mode::ViNormal {
            self.buffer.clamp_vi();
        }
    }

    pub fn visible_shell(&self) -> Option<&Shell> {
        self.shell
            .as_ref()
            .filter(|s| s.pane != ShellPane::Hidden && !matches!(self.panel, Panel::Help))
    }

    pub fn shell_focused(&self) -> bool {
        self.shell
            .as_ref()
            .is_some_and(|s| s.pane == ShellPane::Focused)
    }

    pub fn focus_shell(&mut self, focused: bool) {
        let Some(shell) = &mut self.shell else { return };
        let target = if focused {
            ShellPane::Focused
        } else {
            ShellPane::Unfocused
        };
        if shell.pane != ShellPane::Hidden && shell.pane != target {
            shell.pane = target;
            self.reset_pending_input();
        }
    }

    pub fn select_source(&mut self, anchor: usize, head: usize) {
        self.focus_shell(false);
        self.reset_pending_input();
        self.found = None;
        self.buffer.go(anchor, false);
        if head != anchor {
            self.buffer.go(head, true);
        }
        if self.mode == Mode::ViNormal {
            self.buffer.clamp_vi();
        }
    }

    pub fn copy_terminal_text(&mut self, text: String) {
        self.clipboard = Clipboard::TerminalOutput(text);
        self.message = "Terminal selection copied".into();
    }

    pub fn shell_height(&self, window_height: u16) -> usize {
        shell::pane_height(
            usize::from(window_height.saturating_sub(2)),
            self.preferred_shell_rows,
        )
    }

    pub fn preferred_shell_rows(&self) -> Option<usize> {
        self.preferred_shell_rows
    }

    pub fn set_shell_height(&mut self, requested: usize) {
        let body = usize::from(self.size.1.saturating_sub(2));
        let rows = shell::pane_height(body, Some(requested));
        if rows != self.shell_height(self.size.1) {
            self.set_shell_preference(Some(rows));
        }
    }

    pub fn set_shell_preference(&mut self, preferred: Option<usize>) {
        if self.preferred_shell_rows != preferred {
            self.preferred_shell_rows = preferred;
            self.resize(self.size);
        }
    }

    fn shell_content_size(&self) -> (u16, u16) {
        (
            self.size.0,
            self.shell_height(self.size.1).saturating_sub(1) as u16,
        )
    }

    pub fn resize(&mut self, size: (u16, u16)) {
        self.size = size;
        let content_size = self.shell_content_size();
        if let Some(shell) = &mut self.shell {
            if let Err(e) = shell.resize(content_size) {
                self.shell = None;
                self.message = format!("Terminal resize failed: {e}");
            }
        }
    }

    fn reset_pending_input(&mut self) {
        self.completion = None;
        self.vi_prefix = ViPrefix::default();
        self.buffer.end_typing();
        self.message.clear();
    }

    fn toggle_shell(&mut self) {
        self.reset_pending_input();
        if let Some(shell) = &mut self.shell {
            shell.pane = if shell.pane == ShellPane::Hidden {
                ShellPane::Focused
            } else {
                ShellPane::Hidden
            };
            return;
        }
        let directory = self
            .file
            .path
            .as_deref()
            .and_then(Path::parent)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| Path::new("."));
        match Shell::open(directory, self.shell_content_size()) {
            Ok(shell) => self.shell = Some(shell),
            Err(e) => self.message = format!("Could not open terminal: {e}"),
        }
    }

    pub fn poll_shell(&mut self) -> bool {
        let visible = self.visible_shell().is_some();
        let Some(shell) = &mut self.shell else {
            return false;
        };
        let notice = match shell.poll() {
            Ok((changed, None)) => return visible && changed,
            Ok((_, Some(status))) => format!("Terminal closed ({status})"),
            Err(e) => format!("Terminal I/O failed: {e}"),
        };
        self.shell = None;
        if visible {
            self.message = notice;
        }
        visible
    }

    fn prompt(&mut self, kind: PromptKind, value: String) {
        self.panel = Panel::Prompt(Input {
            kind,
            cursor: value.len(),
            value,
        });
    }

    fn request(&mut self, action: Action) {
        if self.file.dirty(self.buffer.text()) {
            self.panel = Panel::Confirm(action);
        } else {
            self.finish(action);
        }
    }

    fn finish(&mut self, action: Action) {
        match action {
            Action::Quit => self.quit = true,
            Action::Open(path) => match ScriptFile::open(path.clone()) {
                Ok(file) => {
                    self.buffer = Buffer::new(file.original.clone().unwrap_or_default());
                    self.syntax.refresh(self.buffer.text());
                    self.file = file;
                    self.found = None;
                    self.message = format!("Opened {}", path.display());
                }
                Err(e) => self.message = format!("Open {}: {e}", path.display()),
            },
        }
    }

    fn save(&mut self, path: Option<PathBuf>, then: Option<Action>) {
        let Some(path) = path.or_else(|| self.file.path.clone()) else {
            self.prompt(PromptKind::SaveAs(then), String::new());
            return;
        };
        match self.file.save(path.clone(), self.buffer.text()) {
            Ok(()) => {
                self.message = format!("Saved {}", path.display());
                if let Some(action) = then {
                    self.finish(action)
                }
            }
            Err(e) => self.message = format!("Save {}: {e}", path.display()),
        }
    }

    fn search(&mut self, forward: bool, include_cursor: bool, count: usize) {
        if self.search.is_empty() {
            self.prompt(PromptKind::Find, String::new());
            return;
        }
        let b = &self.buffer;
        let source = b.text();
        let pattern = self.search.as_str();
        let hit = if forward {
            let from = if include_cursor {
                b.cursor()
            } else {
                b.next(b.cursor())
            };
            let matches = |mut from| {
                std::iter::from_fn(move || {
                    let at = from + source[from..].find(pattern)?;
                    from = b.next(at);
                    Some(at)
                })
            };
            wrapped_match(count, matches(from), matches(0))
        } else {
            let matches = source.rmatch_indices(pattern).map(|(at, _)| at);
            wrapped_match(
                count,
                matches.clone().skip_while(|&at| at >= b.cursor()),
                matches,
            )
        };
        if let Some(at) = hit {
            self.buffer.go(at, false);
            self.found = Some(at..at + self.search.len());
            self.message = format!("Find: {}   F3 next", self.search);
        } else {
            self.message = format!("No match for {}", self.search);
        }
    }

    fn format(&mut self) {
        self.message = match language::format_buffer(&mut self.buffer) {
            Ok(true) => "Formatted".into(),
            Ok(false) => "Already formatted".into(),
            Err(e) => e,
        };
    }

    fn check_syntax(&mut self) {
        self.message = match language::check_syntax(self.buffer.text()) {
            Ok(()) => "Syntax OK".into(),
            Err(e) => {
                self.buffer
                    .go_to_source(e.line.max(1) as u32, e.col.max(0) as u32);
                e.message
            }
        };
    }

    fn launch(&mut self, kind: Kind) {
        self.reset_pending_input();
        self.found = None;
        match Execution::start(
            kind,
            self.buffer.text(),
            self.file.path.as_deref(),
            &self.buffer.breakpoints,
        ) {
            Ok(run) => self.panel = Panel::Execution(Box::new(run)),
            Err(e) => self.message = format!("Could not start {}: {e}", kind.name()),
        }
    }

    pub fn execution_active(&self) -> bool {
        matches!(&self.panel, Panel::Execution(run) if run.active())
    }

    pub fn poll_execution(&mut self) -> bool {
        let Panel::Execution(run) = &mut self.panel else {
            return false;
        };
        let was_positioned = run.location().is_some();
        let changed = run.poll(&self.buffer.breakpoints);
        if changed && !was_positioned {
            if let Some(at) = run.entry_location() {
                self.buffer.go_to_source(at.line, at.column);
            }
        }
        changed
    }

    fn breakpoint(&mut self) {
        let action = if self.buffer.toggle_breakpoint() {
            "set"
        } else {
            "removed"
        };
        self.message = format!("Breakpoint {action} at line {}", self.buffer.row() + 1);
    }

    fn execution_key(&mut self, mut run: Box<Execution>, key: KeyEvent, body: usize) {
        self.message.clear();
        let page = execution::pane_height(body).saturating_sub(1).max(1);
        let limit = run.rows().saturating_sub(page);
        match key.code {
            KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                drop(run);
                self.request(Action::Quit);
                return;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => run.stop(),
            KeyCode::Char(_) if !printable(key) => {}
            KeyCode::Esc if !run.active() => return,
            KeyCode::Esc | KeyCode::F(12) | KeyCode::Char('x') => run.stop(),
            KeyCode::F(7) | KeyCode::Char('r') if !run.active() => {
                self.launch(Kind::Run);
                return;
            }
            KeyCode::F(8) | KeyCode::Char('d') if !run.active() => {
                self.launch(Kind::Debug);
                return;
            }
            KeyCode::F(8) | KeyCode::Char('c') => run.resume(DebugCommand::Continue),
            KeyCode::F(10) | KeyCode::Char('n') => run.resume(DebugCommand::StepOver),
            KeyCode::F(11) if key.modifiers.contains(KeyModifiers::SHIFT) => {
                run.resume(DebugCommand::StepOut)
            }
            KeyCode::Char('o') => run.resume(DebugCommand::StepOut),
            KeyCode::F(11) | KeyCode::Char('s') => run.resume(DebugCommand::StepInto),
            KeyCode::F(9) | KeyCode::Char('b') => {
                self.buffer.toggle_breakpoint();
                run.sync_breakpoints(&self.buffer.breakpoints);
            }
            KeyCode::Tab | KeyCode::BackTab => run.toggle_tab(),
            KeyCode::Up | KeyCode::Char('k') => self.buffer.vertical(-1, false),
            KeyCode::Down | KeyCode::Char('j') => self.buffer.vertical(1, false),
            KeyCode::PageUp => run.scroll_rows(-(page as isize), page),
            KeyCode::PageDown => run.scroll_rows(page as isize, page),
            KeyCode::Home => run.scroll = if run.tab == Tab::Output { limit } else { 0 },
            KeyCode::End => run.scroll = if run.tab == Tab::Output { 0 } else { limit },
            KeyCode::Left => run.left = run.left.saturating_sub(8),
            KeyCode::Right => run.pan_right(page),
            _ => {}
        }
        self.panel = Panel::Execution(run);
    }

    fn submit(&mut self, input: Input) {
        match input.kind {
            PromptKind::Find => {
                if !input.value.is_empty() {
                    self.search = input.value
                }
                self.search(true, true, 1);
            }
            PromptKind::Command => self.command(input.value.trim()),
            PromptKind::ReplaceFind => {
                if input.value.is_empty() {
                    self.message = "Enter the text to replace".into();
                } else {
                    self.prompt(PromptKind::ReplaceWith(input.value), String::new());
                }
            }
            PromptKind::ReplaceWith(needle) => {
                let source = self.buffer.text();
                let count = source.matches(&needle).count();
                if let Some(at) = source.find(&needle) {
                    let result = source.replace(&needle, &input.value);
                    self.buffer
                        .replace(0..source.len(), &result, at + input.value.len());
                }
                self.message = format!("Replaced {count} matches");
            }
            PromptKind::Open if !input.value.is_empty() => {
                self.request(Action::Open(input.value.into()))
            }
            PromptKind::SaveAs(then) if !input.value.is_empty() => {
                self.save(Some(input.value.into()), then)
            }
            _ => self.message = "A file name is required".into(),
        }
    }

    fn command(&mut self, input: &str) {
        let (cmd, arg) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
        let arg = arg.trim_start();
        match (cmd, arg) {
            ("w", "") => self.save(None, None),
            ("w", path) => self.save(Some(path.into()), None),
            ("q", "") => self.request(Action::Quit),
            ("q!", "") => self.quit = true,
            ("wq", "") => self.save(None, Some(Action::Quit)),
            ("e", "") => self.prompt(PromptKind::Open, String::new()),
            ("e", path) => self.request(Action::Open(path.into())),
            ("format", "") => self.format(),
            ("check", "") => self.check_syntax(),
            ("comment", "") => self.buffer.comment_lines(LineComment::Add),
            ("uncomment", "") => self.buffer.comment_lines(LineComment::Remove),
            ("terminal", "") => self.toggle_shell(),
            ("run", "") => self.launch(Kind::Run),
            ("debug", "") => self.launch(Kind::Debug),
            ("break", "") => self.breakpoint(),
            ("help", "") => self.panel = Panel::Help,
            ("", "") => {}
            _ => self.message = format!("Unknown command: {input}"),
        }
    }

    fn complete(&mut self, indent: bool) {
        if self.buffer.selection().is_some() {
            if indent {
                self.buffer.indent_lines(false);
            }
            return;
        }
        if let Some(c) = self
            .syntax
            .complete(self.buffer.text(), self.buffer.cursor())
        {
            match c.choices.len() {
                0 => self.message = "No completions".into(),
                1 => self.apply_completion(c),
                _ => self.completion = Some(c),
            }
        } else if indent {
            self.buffer
                .insert(&" ".repeat(TAB_STOP - self.buffer.column() % TAB_STOP));
        } else {
            self.message = "No completions here".into();
        }
    }

    fn apply_completion(&mut self, c: Completion) {
        let word = &c.choices[c.selected];
        let end = c.range.start + word.len();
        self.buffer.replace(c.range, word, end);
    }

    fn copy(&mut self, cut: bool, count: usize) {
        let b = &mut self.buffer;
        if let Some(range) = b.selection() {
            self.clipboard = Clipboard::Text(b.text()[range.clone()].to_owned());
            if cut {
                b.delete(false)
            }
        } else {
            let row = b.row();
            let tail = b.rows() - 1;
            // From a real line, the empty row after a final EOL is a terminator.
            let limit = if row < tail && b.start(tail) == b.text().len() {
                tail - 1
            } else {
                tail
            };
            let last = row.saturating_add(count - 1).min(limit);
            let start = b.start(row);
            let separator = if row > 0 {
                &b.text()[b.end(row - 1)..start]
            } else {
                b.newline()
            };
            self.clipboard = Clipboard::Lines {
                text: b.text()[start..b.end(last)].to_owned(),
                separator: separator.to_owned(),
            };
            if cut {
                let range = if last + 1 < b.rows() {
                    start..b.start(last + 1)
                } else {
                    b.previous(start)..b.text().len()
                };
                let cursor =
                    if self.mode == Mode::ViNormal && row > 0 && range.end == b.text().len() {
                        b.start(row - 1)
                    } else {
                        range.start
                    };
                b.replace(range, "", cursor);
            }
        }
        self.message = if cut { "Cut" } else { "Copied" }.into();
    }

    fn paste_clipboard(&mut self, count: usize) {
        let b = &mut self.buffer;
        let line_put = matches!(self.clipboard, Clipboard::Lines { .. }) && b.selection().is_none();
        let eol = match &self.clipboard {
            Clipboard::Lines { separator, .. } if self.mode == Mode::ViNormal && b.rows() == 1 => {
                separator.as_str()
            }
            _ => b.newline(),
        };
        let mut value = match &self.clipboard {
            Clipboard::Text(s) if s.is_empty() => {
                self.message = "Clipboard is empty".into();
                return;
            }
            Clipboard::Lines { text, .. } if line_put => Cow::Owned(format!("{eol}{text}")),
            Clipboard::TerminalOutput(s) if eol != "\n" => Cow::Owned(s.replace('\n', eol)),
            Clipboard::Text(s)
            | Clipboard::TerminalOutput(s)
            | Clipboard::Lines { text: s, .. } => Cow::Borrowed(s.as_str()),
        };
        if count > 1 && !value.is_empty() {
            let mut repeated = String::new();
            if repeated
                .try_reserve_exact(value.len().saturating_mul(count))
                .is_err()
            {
                self.message = "Repeated paste is too large".into();
                return;
            }
            for _ in 0..count {
                repeated.push_str(&value);
            }
            value = Cow::Owned(repeated);
        }
        if line_put {
            let end = b.end(b.row());
            b.replace(end..end, &value, end + eol.len());
        } else {
            let vi_text =
                self.mode == Mode::ViNormal && !matches!(self.clipboard, Clipboard::Lines { .. });
            let range = if vi_text && b.selection().is_none() {
                let at = b.next(b.cursor()).min(b.end(b.row()));
                at..at
            } else {
                b.edit_range()
            };
            let end = range.start + value.len();
            b.replace(range, &value, end);
            if vi_text {
                b.go(b.previous(b.cursor()), false);
            }
        }
    }

    fn key(&mut self, k: KeyEvent, page: usize) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        if !printable(k) || self.mode == Mode::ViNormal {
            self.buffer.end_typing();
        }
        match mem::replace(&mut self.panel, Panel::Editing) {
            Panel::Execution(run) => return self.execution_key(run, k, page),
            Panel::Help => return,
            Panel::Confirm(action) => {
                match k.code {
                    KeyCode::Char('s' | 'S') => self.save(None, Some(action)),
                    KeyCode::Char('d' | 'D') => self.finish(action),
                    KeyCode::Esc | KeyCode::Char('c' | 'C') => {}
                    _ => self.panel = Panel::Confirm(action),
                }
                return;
            }
            Panel::Prompt(mut input) => {
                match k.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => self.submit(input),
                    _ => {
                        input.edit(k);
                        self.panel = Panel::Prompt(input);
                    }
                }
                return;
            }
            Panel::Editing => {}
        }
        self.message.clear();
        self.found = None;
        if let Some(mut c) = self.completion.take() {
            match k.code {
                KeyCode::Esc => return,
                KeyCode::Enter => {
                    self.apply_completion(c);
                    return;
                }
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down => {
                    let n = c.choices.len();
                    let back = matches!(k.code, KeyCode::BackTab | KeyCode::Up) || shift;
                    c.selected = (c.selected + if back { n - 1 } else { 1 }) % n;
                    self.completion = Some(c);
                    return;
                }
                _ => {}
            }
        }
        if self.mode == Mode::ViNormal {
            let command = match k.code {
                KeyCode::Char(c) if printable(k) => Some(c),
                KeyCode::Char('r') if k.modifiers == KeyModifiers::CONTROL => Some('\x12'),
                KeyCode::Enter
                    if k.modifiers.is_empty()
                        && self.vi_prefix.operator.is_none()
                        && self.vi_prefix.digits > 0 =>
                {
                    Some('G')
                }
                KeyCode::Left if !ctrl => Some('h'),
                KeyCode::Right if !ctrl => Some('l'),
                KeyCode::Up if k.modifiers.is_empty() => Some('k'),
                KeyCode::Down if k.modifiers.is_empty() => Some('j'),
                _ => None,
            };
            if let Some(c) = command {
                self.vi_key(c);
                return;
            }
            self.vi_prefix = ViPrefix::default();
        }
        if ctrl {
            match k.code {
                KeyCode::Char('s') => self.save(None, None),
                KeyCode::Char('o') => self.prompt(PromptKind::Open, String::new()),
                KeyCode::Char('q') => self.request(Action::Quit),
                KeyCode::Char('f') => self.prompt(PromptKind::Find, String::new()),
                KeyCode::Char('k') => self.check_syntax(),
                // Legacy terminals send Ctrl+/ as 0x1f, which crossterm decodes as Ctrl+7.
                KeyCode::Char('/' | '_' | '7') => self.buffer.comment_lines(LineComment::Toggle),
                KeyCode::Char('h') => self.prompt(PromptKind::ReplaceFind, String::new()),
                KeyCode::Char('z') => self.buffer.undo(1),
                KeyCode::Char('y' | 'r') => self.buffer.redo(1),
                KeyCode::Char('c') => self.copy(false, 1),
                KeyCode::Char('x') => self.copy(true, 1),
                KeyCode::Char('v') => self.paste_clipboard(1),
                KeyCode::Char('a') if self.mode != Mode::ViNormal => {
                    self.buffer.go(0, false);
                    self.buffer.go(self.buffer.text().len(), true);
                }
                KeyCode::Char(' ' | '@') | KeyCode::Null if self.mode != Mode::ViNormal => {
                    self.complete(false)
                }
                KeyCode::Home => self.buffer.go(0, shift),
                KeyCode::End => self.buffer.go(self.buffer.text().len(), shift),
                KeyCode::Left => self.buffer.go(self.buffer.word(false, 1), shift),
                KeyCode::Right => self.buffer.go(self.buffer.word(true, 1), shift),
                _ => {}
            }
            return;
        }
        let b = &mut self.buffer;
        match k.code {
            KeyCode::F(1) => self.panel = Panel::Help,
            KeyCode::F(2) => {
                self.mode = if self.mode == Mode::Standard {
                    Mode::ViNormal
                } else {
                    Mode::Standard
                };
                b.go(b.cursor(), false);
            }
            KeyCode::F(3) => self.search(!shift, false, 1),
            KeyCode::F(4) => self.format(),
            KeyCode::F(5) => self.prompt(PromptKind::ReplaceFind, String::new()),
            KeyCode::F(6) => self.prompt(PromptKind::SaveAs(None), String::new()),
            KeyCode::F(7) => self.launch(Kind::Run),
            KeyCode::F(8) => self.launch(Kind::Debug),
            KeyCode::F(9) => self.breakpoint(),
            KeyCode::Char('F' | 'f')
                if k.modifiers.contains(KeyModifiers::ALT)
                    && (shift || k.code == KeyCode::Char('F')) =>
            {
                self.format()
            }
            KeyCode::Up => b.vertical(-1, shift),
            KeyCode::Down => b.vertical(1, shift),
            KeyCode::PageUp => b.vertical(-(page as isize), shift),
            KeyCode::PageDown => b.vertical(page as isize, shift),
            KeyCode::Home => b.go(b.start(b.row()), shift),
            KeyCode::End => b.go(b.end(b.row()), shift),
            KeyCode::Left | KeyCode::Right if self.mode != Mode::ViNormal => {
                b.horizontal(k.code == KeyCode::Right, shift)
            }
            KeyCode::Esc => {
                let mut at = b.cursor();
                if self.mode == Mode::ViInsert {
                    self.mode = Mode::ViNormal;
                    at = b.previous(at).max(b.start(b.row()));
                }
                b.go(at, false);
            }
            _ if self.mode == Mode::ViNormal => {}
            KeyCode::Tab if shift => b.indent_lines(true),
            KeyCode::Tab => self.complete(true),
            KeyCode::BackTab => b.indent_lines(true),
            KeyCode::Enter => language::insert_newline(b),
            KeyCode::Backspace => b.delete(true),
            KeyCode::Delete => b.delete(false),
            KeyCode::Char(c) if printable(k) => b.type_char(c),
            _ => {}
        }
    }

    fn vi_key(&mut self, c: char) {
        if self.vi_prefix.push(c) {
            self.message = self.vi_prefix.to_string();
            return;
        }
        let prefix = mem::take(&mut self.vi_prefix);
        if prefix.operator.is_some_and(|(op, _)| op != c) {
            return;
        }
        let count = prefix.count();
        let times = count.unwrap_or(1);
        let b = &mut self.buffer;
        let row = b.row();
        match c {
            'h' | 'l' => b.go(b.line_chars(c == 'l', times), false),
            'j' | 'k' => {
                let lines = times.min(b.rows()) as isize;
                b.vertical(if c == 'j' { lines } else { -lines }, false);
            }
            'w' | 'b' => b.go(b.word(c == 'w', times), false),
            '0' => b.go(b.start(row), false),
            '^' => b.go(b.end(row) - b.line(row).trim_start().len(), false),
            '$' => b.go(
                b.end(row.saturating_add(times - 1).min(b.rows() - 1)),
                false,
            ),
            'G' | 'g' => {
                let line = count.unwrap_or(if c == 'G' { b.rows() } else { 1 });
                b.go(b.start(line.min(b.rows()) - 1), false);
            }
            'd' | 'y' => self.copy(c == 'd', times),
            'x' if b.selection().is_some() => self.copy(true, 1),
            'x' if b.cursor() < b.end(row) => {
                let start = b.cursor();
                let end = b.line_chars(true, times);
                self.clipboard = Clipboard::Text(b.text()[start..end].to_owned());
                b.replace(start..end, "", start);
            }
            'p' => self.paste_clipboard(times),
            'u' => b.undo(times),
            '\x12' => b.redo(times), // Ctrl+R
            'i' | 'a' | 'I' | 'A' | 'o' | 'O' => {
                self.mode = Mode::ViInsert;
                match c {
                    'a' => b.go(b.next(b.cursor()).min(b.end(row)), false),
                    'I' => b.go(b.end(row) - b.line(row).trim_start().len(), false),
                    'A' => b.go(b.end(row), false),
                    'o' => {
                        b.go(b.end(row), false);
                        language::insert_newline(b);
                    }
                    'O' => {
                        let at = b.start(row);
                        let indent = &b.line(row)[..b.line(row).len()
                            - b.line(row).trim_start_matches([' ', '\t']).len()];
                        let value = format!("{indent}{}", b.newline());
                        b.replace(at..at, &value, at + indent.len());
                    }
                    _ => b.go(b.cursor(), false),
                }
            }
            ':' => self.prompt(PromptKind::Command, String::new()),
            '/' => self.prompt(PromptKind::Find, String::new()),
            'n' | 'N' => self.search(c == 'n', false, times),
            _ => {}
        }
    }
}
