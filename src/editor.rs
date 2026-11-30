use crate::buffer::{Buffer, TAB_STOP};
use crate::execution::{self, Execution, Kind, Tab};
use crate::file::ScriptFile;
use crate::language::{self, Completion, Syntax};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use propertee_core::interp::DebugCommand;
use std::mem;
use std::ops::Range;
use std::path::PathBuf;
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
    Line(String),
}

pub struct Editor {
    pub buffer: Buffer,
    pub file: ScriptFile,
    pub syntax: Syntax,
    pub mode: Mode,
    pub panel: Panel,
    pub completion: Option<Completion>,
    pub message: String,
    pub found: Option<Range<usize>>,
    pub quit: bool,
    search: String,
    clipboard: Clipboard,
    vi_prefix: Option<char>,
}

fn printable(key: KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        && matches!(key.code, KeyCode::Char(c) if !c.is_control())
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
            completion: None,
            message: String::new(),
            found: None,
            quit: false,
            search: String::new(),
            clipboard: Clipboard::Text(String::new()),
            vi_prefix: None,
        }
    }

    pub fn handle(&mut self, event: Event, page: usize) {
        let revision = self.buffer.revision;
        match event {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.key(k, page),
            Event::Paste(text) => {
                self.buffer.end_typing();
                self.vi_prefix = None;
                self.completion = None;
                match &mut self.panel {
                    Panel::Prompt(input) => input.insert(&text),
                    Panel::Editing if self.mode != Mode::ViNormal => {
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

    fn search(&mut self, forward: bool, include_cursor: bool) {
        if self.search.is_empty() {
            self.prompt(PromptKind::Find, String::new());
            return;
        }
        let b = &self.buffer;
        let source = b.text();
        let hit = if forward {
            let from = if include_cursor {
                b.cursor()
            } else {
                b.next(b.cursor())
            };
            source[from..]
                .find(&self.search)
                .map(|at| at + from)
                .or_else(|| source.find(&self.search))
        } else {
            source
                .rmatch_indices(&self.search)
                .map(|(at, _)| at)
                .find(|&at| at < b.cursor())
                .or_else(|| source.rfind(&self.search))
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
        self.buffer.end_typing();
        self.completion = None;
        self.found = None;
        self.vi_prefix = None;
        self.message.clear();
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
        let page = execution::pane_height(body).saturating_sub(1).max(1);
        let limit = run.rows().saturating_sub(page);
        let scroll = run.scroll.min(limit);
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
            KeyCode::PageUp if run.tab == Tab::Output => run.scroll = (scroll + page).min(limit),
            KeyCode::PageDown if run.tab == Tab::Variables => {
                run.scroll = (scroll + page).min(limit)
            }
            KeyCode::PageUp | KeyCode::PageDown => run.scroll = scroll.saturating_sub(page),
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
                self.search(true, true);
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

    fn copy(&mut self, cut: bool) {
        let b = &mut self.buffer;
        if let Some(range) = b.selection() {
            self.clipboard = Clipboard::Text(b.text()[range.clone()].to_owned());
            if cut {
                b.delete(false)
            }
        } else {
            let row = b.row();
            self.clipboard = Clipboard::Line(b.line(row).to_owned());
            if cut {
                let range = if row + 1 < b.rows() {
                    b.start(row)..b.start(row + 1)
                } else {
                    b.previous(b.start(row))..b.text().len()
                };
                b.replace(range.clone(), "", range.start);
            }
        }
        self.message = if cut { "Cut" } else { "Copied" }.into();
    }

    fn paste_clipboard(&mut self) {
        let b = &mut self.buffer;
        match &self.clipboard {
            Clipboard::Text(s) if s.is_empty() => self.message = "Clipboard is empty".into(),
            Clipboard::Text(s) => {
                if self.mode == Mode::ViNormal && b.selection().is_none() {
                    b.go(b.next(b.cursor()).min(b.end(b.row())), false);
                }
                b.insert(s);
                if self.mode == Mode::ViNormal {
                    b.go(b.previous(b.cursor()), false);
                }
            }
            Clipboard::Line(line) => {
                if b.selection().is_some() {
                    b.insert(line);
                } else {
                    let end = b.end(b.row());
                    let eol = b.newline();
                    let cursor = end + eol.len();
                    let value = format!("{eol}{line}");
                    b.replace(end..end, &value, cursor);
                }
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
        if !printable(k) {
            self.vi_prefix = None
        }
        if ctrl {
            match k.code {
                KeyCode::Char('s') => self.save(None, None),
                KeyCode::Char('o') => self.prompt(PromptKind::Open, String::new()),
                KeyCode::Char('q') => self.request(Action::Quit),
                KeyCode::Char('f') => self.prompt(PromptKind::Find, String::new()),
                KeyCode::Char('k') => self.check_syntax(),
                KeyCode::Char('h') => self.prompt(PromptKind::ReplaceFind, String::new()),
                KeyCode::Char('z') => self.buffer.undo(),
                KeyCode::Char('y' | 'r') => self.buffer.redo(),
                KeyCode::Char('c') => self.copy(false),
                KeyCode::Char('x') => self.copy(true),
                KeyCode::Char('v') => self.paste_clipboard(),
                KeyCode::Char('a') if self.mode != Mode::ViNormal => {
                    self.buffer.go(0, false);
                    self.buffer.go(self.buffer.text().len(), true);
                }
                KeyCode::Char(' ' | '@') | KeyCode::Null if self.mode != Mode::ViNormal => {
                    self.complete(false)
                }
                KeyCode::Home => self.buffer.go(0, shift),
                KeyCode::End => self.buffer.go(self.buffer.text().len(), shift),
                KeyCode::Left => self.buffer.go(self.buffer.word(false), shift),
                KeyCode::Right => self.buffer.go(self.buffer.word(true), shift),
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
            KeyCode::F(3) => self.search(!shift, false),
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
            _ if self.mode == Mode::ViNormal => self.vi_key(k),
            KeyCode::Tab if shift => b.indent_lines(true),
            KeyCode::Tab => self.complete(true),
            KeyCode::BackTab => b.indent_lines(true),
            KeyCode::Enter => language::insert_newline(b),
            KeyCode::Backspace => b.delete(true),
            KeyCode::Delete => b.delete(false),
            KeyCode::Esc => {
                let mut at = b.cursor();
                if self.mode == Mode::ViInsert {
                    self.mode = Mode::ViNormal;
                    at = b.previous(at).max(b.start(b.row()));
                }
                b.go(at, false);
            }
            KeyCode::Char(c) if printable(k) => b.type_char(c),
            _ => {}
        }
    }

    fn vi_key(&mut self, k: KeyEvent) {
        let c = match k.code {
            KeyCode::Left => 'h',
            KeyCode::Right => 'l',
            KeyCode::Char(c) if printable(k) => c,
            _ => return,
        };
        let b = &mut self.buffer;
        let row = b.row();
        if let Some(prefix) = self.vi_prefix.take() {
            if prefix == c {
                match c {
                    'g' => b.go(0, false),
                    'd' | 'y' => self.copy(c == 'd'),
                    _ => {}
                }
                return;
            }
        }
        match c {
            'h' => b.go(b.previous(b.cursor()).max(b.start(row)), false),
            'l' => b.go(b.next(b.cursor()).min(b.end(row)), false),
            'j' => b.vertical(1, false),
            'k' => b.vertical(-1, false),
            'w' | 'b' => b.go(b.word(c == 'w'), false),
            '0' => b.go(b.start(row), false),
            '^' => b.go(b.end(row) - b.line(row).trim_start().len(), false),
            '$' => b.go(b.end(row), false),
            'G' => b.go(b.start(b.rows() - 1), false),
            'g' | 'd' | 'y' => {
                self.vi_prefix = Some(c);
                self.message = c.to_string();
            }
            'x' if b.selection().is_some() => self.copy(true),
            'x' if b.cursor() < b.end(row) => {
                self.clipboard =
                    Clipboard::Text(b.text()[b.cursor()..b.next(b.cursor())].to_owned());
                b.delete(false);
            }
            'p' => self.paste_clipboard(),
            'u' => b.undo(),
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
            'n' | 'N' => self.search(c == 'n', false),
            _ => {}
        }
    }
}
