use crate::buffer::{Buffer, LineComment, Side, TAB_STOP};
use crate::diff::Diff;
use crate::execution::{DebugPane, Execution, Kind, Location, SourceBreakpoints, State};
use crate::file::{path_key, ScriptFile};
use crate::language::{self, Completion, Highlighting, Language, Signature, Syntax};
use crate::runtime::{CheckResult, SyntaxCheck};
use crate::shell::{self, Shell, ShellPane};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use propertee_cli::args::Options;
use propertee_core::interp::DebugCommand;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::mem;
use std::ops::{Deref, DerefMut, Range};
use std::path::{Path, PathBuf};
use std::time::Duration;
use unicode_segmentation::UnicodeSegmentation;

mod arguments;
mod browser;
mod compare;
mod file_menu;
mod services;
mod session;
mod tabs;
mod vi;
use arguments::ArgumentHistory;
pub use arguments::{ArgumentField, ArgumentPrompt, ArgumentRow};
pub use browser::{BrowserPurpose, FileBrowser};
pub use file_menu::{FileAction, FileMenu};
use services::Services;
use vi::{Operator, ViInput};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Standard,
    ViNormal,
    ViInsert,
    ViVisual,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "EDIT",
            Self::ViNormal => "VI NORMAL",
            Self::ViInsert => "VI INSERT",
            Self::ViVisual => "VI VISUAL",
        }
    }

    pub fn vi_command(self) -> bool {
        matches!(self, Self::ViNormal | Self::ViVisual)
    }
}

pub enum Action {
    Close,
    Quit {
        remaining: Vec<usize>,
        active: usize,
        first_file_pane: usize,
        diff: Option<Box<Diff>>,
    },
}

pub enum PromptKind {
    SaveAs(Option<Action>),
    Find { forward: bool },
    Evaluate(EvalRecall),
    ReplaceFind,
    ReplaceWith(String),
    Command,
}

impl PromptKind {
    pub fn label(&self) -> &'static str {
        match self {
            PromptKind::SaveAs(_) => "Save as: ",
            PromptKind::Find { forward: true } => "Find: ",
            PromptKind::Find { forward: false } => "Find backward: ",
            PromptKind::Evaluate(_) => "Evaluate: ",
            PromptKind::ReplaceFind => "Replace all - find: ",
            PromptKind::ReplaceWith(_) => "Replace all - with: ",
            PromptKind::Command => ":",
        }
    }
}

#[derive(Default)]
pub struct EvalRecall {
    offset: usize, // zero is the draft, one is the newest expression
    draft: Input,
}

impl EvalRecall {
    fn navigate(&mut self, key: KeyCode, history: &[String], input: &mut Input) {
        let next = match key {
            KeyCode::Up if self.offset < history.len() => self.offset + 1,
            KeyCode::Down if self.offset > 0 => self.offset - 1,
            _ => return,
        };
        if self.offset == 0 {
            self.draft = mem::take(input);
        }
        self.offset = next;
        *input = if next == 0 {
            mem::take(&mut self.draft)
        } else {
            Input::from(history[history.len() - next].clone())
        };
    }
}

#[derive(Default)]
pub struct Input {
    pub value: String,
    pub cursor: usize,
}

impl From<String> for Input {
    fn from(value: String) -> Self {
        Self {
            cursor: value.len(),
            value,
        }
    }
}

impl Input {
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
    FileMenu(FileMenu),
    Browser(FileBrowser),
    Arguments(ArgumentPrompt),
    Prompt(PromptKind, Input),
    Confirm(Action),
}

enum Clipboard {
    Text(String),
    Lines { text: String, separator: String },
    Output(String),
}

impl Clipboard {
    fn plain_text(&self) -> Cow<'_, str> {
        match self {
            Self::Text(text) | Self::Output(text) => Cow::Borrowed(text),
            Self::Lines { text, separator } => Cow::Owned(format!("{text}{separator}")),
        }
    }

    // Only fall back to the register when there is no desktop clipboard.
    // An empty clipboard or a timeout must not paste a stale copy into the shell.
    fn for_paste(&self, system: io::Result<String>) -> (Cow<'_, str>, &'static str) {
        match system {
            Ok(text) if text.is_empty() => ("".into(), "System clipboard contains no text"),
            Ok(text) => (text.into(), ""),
            Err(e) if e.kind() == io::ErrorKind::NotConnected => {
                let text = self.plain_text();
                let message = if text.is_empty() {
                    "System clipboard unavailable. Use terminal Paste"
                } else {
                    "Pasted Flatcode copy (system clipboard unavailable)"
                };
                (text, message)
            }
            Err(_) => (
                "".into(),
                "Could not read system clipboard. Use terminal Paste",
            ),
        }
    }
}

pub struct Document {
    mirror_divider: Option<(usize, usize)>,
    pub buffer: Buffer,
    pub file: ScriptFile,
    language_override: Option<Language>,
    pub syntax: Option<Highlighting>,
    pub mode: Mode,
    pub panel: Panel,
    pub execution: Option<Box<Execution>>,
    execution_revision: u64,
    // While stepping through an import, the entry tab still owns the worker and output.
    debug_owner: Option<usize>,
    syntax_check: Option<SyntaxCheck>,
    pub services: Services,
    pub completion: Option<Completion>,
    pub signature: Option<Signature>,
    pub message: String,
    pub found: Option<Range<usize>>,
    search: String,
    search_forward: bool,
    vi: ViInput,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BottomTab {
    Output,
    Terminal,
    Variables,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Repaint {
    None,
    Shell,
    All,
}

// A file opened from Output can show the entry tab's results without owning
// its worker. Only a diagnostic jump adds a source marker.
struct OutputJump {
    owner: usize,
    at: Option<Location>,
    revision: u64,
}

pub struct Editor {
    pub runtime: Option<PathBuf>,
    propertee_lsp: language::lsp::ProperTee,
    tabs: Vec<Document>,
    active: usize,
    output_jump: Option<OutputJump>,
    pub file_panes: bool,
    pub(crate) first_file_pane: usize,
    pub show_line_numbers: bool,
    pub wrap_source: bool,
    pub diff: Option<Diff>,
    pub shell: Option<Shell>,
    pub quit: bool,
    pub argument_history: ArgumentHistory,
    clipboard: Clipboard,
    clipboard_pending: bool,
    size: (u16, u16),
    file_dividers: HashMap<(usize, usize), (usize, usize)>,
    preferred_bottom_rows: Option<usize>,
    pub(crate) variables_right: bool,
    pub(crate) preferred_variables_cols: Option<usize>,
}

// Editing operations and the screen address the document in the active tab.
impl Deref for Editor {
    type Target = Document;

    fn deref(&self) -> &Document {
        &self.tabs[self.active]
    }
}

impl DerefMut for Editor {
    fn deref_mut(&mut self) -> &mut Document {
        &mut self.tabs[self.active]
    }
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

impl Document {
    fn new(file: ScriptFile, mode: Mode) -> Self {
        let mut buffer = Buffer::new(file.original.clone().unwrap_or_default());
        if mode == Mode::ViVisual {
            buffer.begin_inclusive_selection();
        }
        let language = Language::detect(file.path.as_deref(), buffer.text());
        Self {
            mirror_divider: None,
            language_override: None,
            syntax: Highlighting::for_language(language, buffer.text()),
            services: Services::new(&file, &buffer, language),
            buffer,
            file,
            mode,
            panel: Panel::Editing,
            execution: None,
            execution_revision: 0,
            debug_owner: None,
            syntax_check: None,
            completion: None,
            signature: None,
            message: String::new(),
            found: None,
            search: String::new(),
            search_forward: true,
            vi: ViInput::new(mode),
        }
    }

    pub fn propertee(&self) -> Option<&Syntax> {
        match &self.syntax {
            Some(Highlighting::ProperTee(syntax)) => Some(syntax),
            _ => None,
        }
    }

    pub fn dirty(&self) -> bool {
        self.file.dirty(self.buffer.text())
    }

    fn shows_execution(&self, run: &Execution) -> bool {
        matches!(
            self.panel,
            Panel::Editing | Panel::FileMenu(_) | Panel::Prompt(PromptKind::Evaluate(_), _)
        ) || !run.active() && matches!(self.panel, Panel::Prompt(..) | Panel::Confirm(_))
    }

    pub fn execution_for_source(&self) -> Option<&Execution> {
        self.execution.as_deref().filter(|run| {
            self.execution_revision == self.buffer.revision && self.shows_execution(run)
        })
    }

    fn reset_pending_input(&mut self) {
        self.services.cancel_action();
        self.services.cancel_completion();
        self.services.cancel_signature();
        self.completion = None;
        self.signature = None;
        if let Some(run) = &mut self.execution {
            run.images.selected = None;
        }
        self.vi.reset(self.mode);
        self.buffer.end_typing();
        self.message.clear();
    }

    fn paste_text(&mut self, text: &str, explicit: bool) {
        self.buffer.end_typing();
        self.vi.reset(self.mode);
        self.completion = None;
        self.message.clear();
        if text.is_empty() {
            return;
        }
        match &mut self.panel {
            Panel::Arguments(prompt) => prompt.paste(text),
            Panel::Browser(browser) => browser.input.insert(text),
            Panel::Prompt(_, input) => input.insert(text),
            Panel::Editing if explicit || !self.mode.vi_command() => {
                self.finish_visual(true);
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                self.buffer
                    .insert(&text.replace('\n', self.buffer.newline()));
            }
            _ => {}
        }
    }

    pub fn focus_pane(&mut self, side: Side) {
        if self.buffer.split_side() == Some(side.other()) {
            self.finish_visual(true);
            self.buffer.focus_side(side);
            if self.mode == Mode::ViNormal {
                self.buffer.clamp_vi();
            }
            self.reset_pending_input();
            self.found = None;
        }
    }

    fn prompt(&mut self, kind: PromptKind, value: String) {
        self.panel = Panel::Prompt(kind, Input::from(value));
    }

    fn prompt_evaluate(&mut self) {
        self.prompt(PromptKind::Evaluate(EvalRecall::default()), String::new());
    }

    fn browse(&mut self, purpose: BrowserPurpose) {
        self.reset_pending_input();
        self.panel = Panel::Browser(FileBrowser::new(self.file.path.as_deref(), purpose));
    }

    fn search(&mut self, forward: bool, include_cursor: bool, count: usize) {
        if self.search.is_empty() {
            self.prompt(PromptKind::Find { forward }, String::new());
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
                matches
                    .clone()
                    .skip_while(|&at| at > b.cursor() || (!include_cursor && at == b.cursor())),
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

    pub fn language(&self) -> Language {
        self.language_override
            .unwrap_or_else(|| Language::detect(self.file.path.as_deref(), self.buffer.text()))
    }

    fn comment_lines(&mut self, action: LineComment) {
        let prefix = if self.language().is_script() {
            "# "
        } else {
            "// "
        };
        self.buffer.comment_lines(action, prefix);
    }

    fn format(&mut self) {
        if self.services.action(language::lsp::Action::Format) {
            self.message = "Formatting…".into();
            return;
        }
        self.format_local();
    }

    fn format_local(&mut self) {
        let result = match self.language() {
            Language::Python | Language::Bash => return self.start_formatter(),
            Language::Json => language::format_json_buffer(&mut self.buffer),
            Language::ProperTee => language::format_buffer(&mut self.buffer),
            other => {
                let name = if other == Language::Plain {
                    "plain text"
                } else {
                    other.name()
                };
                self.message = format!("Formatting is off for {name}");
                return;
            }
        };
        self.report_format(result);
    }

    fn report_format(&mut self, result: Result<bool, String>) {
        self.message = match result {
            Ok(true) => "Formatted".into(),
            Ok(false) => "Already formatted".into(),
            Err(e) => e,
        };
    }

    fn check_syntax_with(&mut self, runtime: Option<&Path>) {
        self.syntax_check = None;
        let language = self.language();
        let Some(path) = self
            .services
            .path
            .as_deref()
            .filter(|_| language != Language::Plain)
        else {
            self.message = "Syntax checking is off for plain text".into();
            return;
        };
        match SyntaxCheck::start(
            language,
            runtime,
            path,
            self.buffer.text(),
            self.buffer.revision,
            self.propertee(),
        ) {
            Ok(Some(check)) => {
                self.syntax_check = Some(check);
                self.message = "Checking syntax…".into();
            }
            Ok(None) => self.check_builtin(),
            Err(e) => self.message = format!("Syntax check: {e}"),
        }
    }

    fn poll_check(&mut self) -> bool {
        let Some(check) = &mut self.syntax_check else {
            return false;
        };
        if check.revision != self.buffer.revision
            || self.services.path.as_ref() != Some(&check.path)
        {
            self.syntax_check = None;
            if self.message == "Checking syntax…" {
                self.message.clear();
            }
            return true;
        }
        match check.poll() {
            Ok(None) => return false,
            Ok(Some(CheckResult::Builtin)) => {
                self.check_builtin();
                self.message.push_str(" (bundled parser)");
            }
            Ok(Some(CheckResult::Passed)) => {
                let language = self.language();
                let name = if language.is_script() {
                    language.name()
                } else {
                    "external runtime"
                };
                self.message = format!("Syntax OK ({name})");
            }
            Ok(Some(CheckResult::Diagnostic(message, at))) => self.check_error(message, at),
            Err(e) => self.message = format!("Syntax check: {e}"),
        }
        self.syntax_check = None;
        true
    }

    fn check_error(&mut self, message: String, at: Option<(u32, u32)>) {
        if let Some((line, column)) = at {
            self.buffer.go_to_source(line, column);
        }
        self.message = self.tool_message(message);
    }

    fn check_builtin(&mut self) {
        let text = self.buffer.text();
        let imports = self
            .services
            .path
            .as_deref()
            .zip(self.propertee())
            .and_then(|(path, syntax)| {
                crate::resolver::DocumentImports::new(path, syntax.imports(text))
            });
        if let CheckResult::Diagnostic(message, at) = CheckResult::bundled(text, imports) {
            self.check_error(message, at);
        } else {
            self.message = "Syntax OK".into();
        }
    }

    fn insert_newline(&mut self) {
        if self.propertee().is_some() {
            language::insert_newline(&mut self.buffer);
        } else {
            let newline = self.buffer.newline().to_owned();
            self.buffer.insert(&newline);
        }
    }

    fn update_signature(&mut self, edited: bool) {
        let cursor = self.buffer.cursor();
        let source = self.buffer.text();
        let previous = self.signature.take();
        if self.mode.vi_command() || self.buffer.selection().is_some() {
            self.services.cancel_signature();
            return;
        }
        // Trigger on the opening parenthesis and restore the outer call on ')'.
        // Merely browsing a file should not open popups.
        if previous.is_some()
            || self.services.call.is_some()
            || edited && source[..cursor].ends_with(['(', ')', ','])
        {
            if self.services.has_propertee() {
                let context = self
                    .propertee()
                    .and_then(|s| s.signature_context(source, cursor));
                if self.services.request_signature(context, cursor) {
                    self.signature = previous;
                    return;
                }
            }
            // A module may have unsaved changes in another tab. While its
            // signature is in flight, don't flash the older one from disk.
            let path = self
                .services
                .path
                .as_deref()
                .filter(|_| !self.services.has_propertee());
            self.signature = self
                .propertee()
                .and_then(|syntax| syntax.signature(source, cursor, path, previous));
        }
    }

    fn complete(&mut self, indent: bool) {
        if self.buffer.selection().is_some() {
            if indent {
                self.buffer.indent_lines(false);
            }
            return;
        }
        if self
            .services
            .complete(&self.buffer, self.syntax.as_ref(), indent)
        {
            return;
        }
        self.complete_local(indent);
    }

    fn complete_local(&mut self, indent: bool) {
        if let Some(c) = self.syntax.as_ref().and_then(|syntax| {
            syntax.complete(
                self.buffer.text(),
                self.buffer.cursor(),
                self.services.path.as_deref(),
            )
        }) {
            self.show_completion(c);
        } else if indent {
            self.buffer
                .insert(&" ".repeat(TAB_STOP - self.buffer.column() % TAB_STOP));
        } else {
            self.message = "No completions here".into();
        }
    }

    fn show_completion(&mut self, c: Completion) {
        match c.choices.len() {
            0 => self.message = "No completions".into(),
            1 if c.range.start != self.buffer.cursor() => self.apply_completion(c),
            _ => self.completion = Some(c),
        }
    }

    fn apply_completion(&mut self, c: Completion) {
        let word = &c.choices[c.selected];
        let end = c.range.start + word.len();
        self.buffer.replace(c.range, word, end);
    }
}

impl Editor {
    fn execution_tab(&self) -> usize {
        self.debug_owner
            .or_else(|| self.output_jump.as_ref().map(|jump| jump.owner))
            .unwrap_or(self.active)
    }

    pub fn current_execution(&self) -> Option<&Execution> {
        self.tabs[self.execution_tab()].execution.as_deref()
    }

    pub fn current_execution_mut(&mut self) -> Option<&mut Execution> {
        let index = self.execution_tab();
        self.tabs[index].execution.as_deref_mut()
    }

    pub fn visible_execution(&self) -> Option<&Execution> {
        self.current_execution()
            .filter(|run| self.shows_execution(run))
    }

    pub fn focused_execution(&self) -> Option<&Execution> {
        self.current_execution()
            .filter(|r| r.focused && matches!(self.panel, Panel::Editing))
    }

    pub fn focus_output(&mut self, focused: bool) {
        if let Some(run) = self
            .current_execution_mut()
            .filter(|r| r.can_edit_source() && r.focused != focused)
        {
            run.focused = focused;
            run.images.selected = None;
            self.reset_pending_input();
        }
    }

    fn accepts_paste(&self) -> bool {
        match &self.panel {
            Panel::Editing => self.debug_owner.is_none() && self.focused_execution().is_none(),
            Panel::Arguments(prompt) => {
                matches!(prompt.field, ArgumentField::Args | ArgumentField::Props)
            }
            Panel::Browser(_) | Panel::Prompt(..) => true,
            Panel::Help | Panel::FileMenu(_) | Panel::Confirm(_) => false,
        }
    }

    pub fn source_location(&self, tab: usize) -> Option<(&Location, bool)> {
        let doc = &self.tabs[tab];
        if let Some(at) = self
            .output_jump
            .as_ref()
            .filter(|jump| tab == self.active && jump.revision == doc.buffer.revision)
            .and_then(|jump| jump.at.as_ref())
        {
            return Some((at, true));
        }
        if let Some(owner) = doc.debug_owner {
            let run = self.tabs[owner].execution.as_deref()?;
            return Some((run.location()?, false));
        }
        let run = doc.execution_for_source()?;
        Some((run.entry_location()?, matches!(run.state, State::Failed(_))))
    }

    fn launch_default(&mut self, kind: Kind) {
        if self.current_execution().is_some_and(Execution::active) {
            self.message = "Already running. Press F12 to stop first.".into();
            return;
        }
        self.launch(kind, Options::default());
    }

    fn launch(&mut self, kind: Kind, options: Options) {
        // From a borrowed Output pane rerun its entry file. From the editor
        // run the file being edited, as for any other tab.
        if self.debug_owner.is_some() || self.focused_execution().is_some() {
            self.select_tab(self.execution_tab());
        }
        self.output_jump = None;
        self.detach_debug_module(self.active);
        let mut breaks = SourceBreakpoints::new();
        if kind == Kind::Debug {
            for (index, doc) in self.tabs.iter().enumerate() {
                if doc.buffer.breakpoints.is_empty() {
                    continue;
                }
                let source = if index == self.active {
                    None
                } else if let Some(path) = &doc.file.path {
                    Some(path_key(path).to_string_lossy().into_owned())
                } else {
                    continue;
                };
                breaks.insert(source, doc.buffer.breakpoints.clone());
            }
        }
        self.reset_pending_input();
        self.found = None;
        // Finish cancelling the old worker before the new script can produce side effects.
        self.services.cancel_format();
        self.execution.take_if(|r| r.active() || r.can_evaluate());
        match Execution::start(
            self.language(),
            kind,
            self.buffer.text(),
            self.file.path.as_deref(),
            breaks,
            options,
            self.runtime.as_deref(),
        ) {
            Ok(run) => {
                self.hide_shell();
                self.execution = Some(Box::new(run));
                self.execution_revision = self.buffer.revision;
            }
            Err(e) => self.message = format!("Could not start {}: {e}", kind.name()),
        }
    }

    fn breakpoint(&mut self) {
        let action = if self.buffer.toggle_breakpoint() {
            "set"
        } else {
            "removed"
        };
        self.sync_current_breakpoints();
        self.message = format!("Breakpoint {action} at line {}", self.buffer.row() + 1);
    }

    fn sync_current_breakpoints(&mut self) {
        let lines = self.buffer.breakpoints.clone();
        if let Some(run) = &mut self.execution {
            run.sync_breakpoints(None, &lines);
        }
        if let Some(path) = self.file.path.clone() {
            self.sync_module_breakpoints(&path, &lines);
        }
    }

    fn sync_module_breakpoints(&mut self, path: &Path, lines: &BTreeSet<u32>) {
        let source = path_key(path).to_string_lossy().into_owned();
        for (i, doc) in self.tabs.iter_mut().enumerate() {
            if i != self.active {
                if let Some(run) = &mut doc.execution {
                    run.sync_breakpoints(Some(source.clone()), lines);
                }
            }
        }
    }

    fn execution_key(&mut self, key: KeyEvent, page: usize) -> bool {
        if self.focused_execution().is_some() {
            self.message.clear();
            if matches!(key.code, KeyCode::Char('[' | ']')) && key.modifiers.is_empty() {
                self.select_bottom(BottomTab::Output);
                let rows = self.pane_height(self.size.1);
                let delta = if key.code == KeyCode::Char('[') {
                    -1
                } else {
                    1
                };
                if let Some(run) = self.current_execution_mut() {
                    run.scroll_progress(delta, rows);
                }
                return true;
            }
        }
        let Some(run) = self.current_execution_mut() else {
            return false;
        };
        match (key.modifiers, key.code) {
            (KeyModifiers::ALT, KeyCode::Char('o')) if run.can_edit_source() => {
                if key.kind == KeyEventKind::Press {
                    if !run.focused || self.visible_shell().is_some() {
                        self.select_bottom(BottomTab::Output);
                    } else {
                        self.focus_output(false);
                    }
                }
                return true;
            }
            (KeyModifiers::NONE, KeyCode::F(12)) => {
                if key.kind == KeyEventKind::Press {
                    if run.active() {
                        run.stop();
                        self.hide_shell();
                    } else {
                        let owner = self.execution_tab();
                        self.tabs[owner].execution = None;
                        self.output_jump = None;
                        self.reset_pending_input();
                    }
                }
                return true;
            }
            _ => {}
        }
        if !run.focused {
            return false;
        }
        match key.code {
            KeyCode::Enter | KeyCode::Char('m')
                if key.kind == KeyEventKind::Press && key.modifiers.is_empty() =>
            {
                if let Some(path) = run.images.selected.take() {
                    self.message = run.images.open(path, key.code == KeyCode::Char('m'));
                }
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                run.stop();
                self.hide_shell();
            }
            KeyCode::Char(_) if !printable(key) => {}
            KeyCode::Esc if run.can_edit_source() => {
                self.focus_output(false);
                // Let vi use this same Esc to leave insert or visual mode.
                return !matches!(self.mode, Mode::ViInsert | Mode::ViVisual);
            }
            KeyCode::Char('x') => {
                run.stop();
                self.hide_shell();
            }
            KeyCode::F(7) | KeyCode::Char('r') if !run.active() => self.launch_default(Kind::Run),
            KeyCode::F(8) | KeyCode::Char('d') if !run.active() => self.launch_default(Kind::Debug),
            KeyCode::F(8) | KeyCode::Char('c') => self.resume_debugger(DebugCommand::Continue),
            KeyCode::Char('e') if run.can_evaluate() => {
                if !run.active() {
                    run.show_variables();
                }
                self.hide_shell();
                self.prompt_evaluate();
            }
            KeyCode::F(10) | KeyCode::Char('n') => self.resume_debugger(DebugCommand::StepOver),
            KeyCode::F(11) if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.resume_debugger(DebugCommand::StepOut)
            }
            KeyCode::Char('o') => self.resume_debugger(DebugCommand::StepOut),
            KeyCode::F(11) | KeyCode::Char('s') => self.resume_debugger(DebugCommand::StepInto),
            KeyCode::F(9) | KeyCode::Char('b') => self.breakpoint(),
            KeyCode::Tab | KeyCode::BackTab if run.has_variables_pane() => {
                let target = match run.pane {
                    DebugPane::Variables => BottomTab::Output,
                    DebugPane::Output => BottomTab::Variables,
                };
                self.select_bottom(target);
            }
            KeyCode::Up | KeyCode::Char('k') => self.buffer.vertical(-1, false),
            KeyCode::Down | KeyCode::Char('j') => self.buffer.vertical(1, false),
            KeyCode::PageUp => run.scroll_rows(run.pane, -(page as isize), page),
            KeyCode::PageDown => run.scroll_rows(run.pane, page as isize, page),
            KeyCode::Home => run.scroll_rows(run.pane, -isize::MAX, page),
            KeyCode::End => run.scroll_rows(run.pane, isize::MAX, page),
            KeyCode::Left if run.pane == DebugPane::Variables => {
                run.variables_left = run.variables_left.saturating_sub(8)
            }
            KeyCode::Right if run.pane == DebugPane::Variables => run.pan_right(page),
            _ => {}
        }
        true
    }

    fn resume_debugger(&mut self, command: DebugCommand) {
        if let Some(run) = self
            .current_execution_mut()
            .filter(|r| matches!(r.state, State::Paused(_)))
        {
            run.resume(command);
            self.hide_shell();
        }
    }

    pub fn new(file: ScriptFile, mode: Mode) -> Self {
        Self {
            tabs: vec![Document::new(file, mode)],
            active: 0,
            output_jump: None,
            runtime: None,
            propertee_lsp: Default::default(),
            file_panes: false,
            first_file_pane: 0,
            show_line_numbers: true,
            wrap_source: false,
            diff: None,
            shell: None,
            quit: false,
            argument_history: ArgumentHistory::user(),
            clipboard: Clipboard::Text(String::new()),
            clipboard_pending: false,
            size: (80, 24),
            file_dividers: HashMap::new(),
            preferred_bottom_rows: None,
            variables_right: false,
            preferred_variables_cols: None,
        }
    }

    pub fn handle(
        &mut self,
        event: Event,
        page: usize,
        read_clipboard: impl FnOnce() -> io::Result<String>,
    ) -> Repaint {
        if matches!(event, Event::Key(k) if k.kind != KeyEventKind::Release)
            || matches!(event, Event::Paste(_) | Event::Resize(..))
        {
            // A delayed reply must not move the caret after the next input.
            self.services.cancel_definition();
            let dismissed = self.clear_hover();
            if dismissed && matches!(event, Event::Key(k) if k.code == KeyCode::Esc) {
                return Repaint::All;
            }
        }
        if let Event::Resize(width, height) = event {
            self.resize((width, height));
            return Repaint::All;
        }
        if matches!(event, Event::Key(k) if k.modifiers == KeyModifiers::ALT && k.code == KeyCode::Char('n'))
            && (self.diff.is_some()
                || (matches!(self.panel, Panel::Editing) && !self.shell_focused()))
        {
            if matches!(event, Event::Key(k) if k.kind == KeyEventKind::Press) {
                self.set_line_numbers(!self.show_line_numbers);
            }
            return Repaint::All;
        }
        if self.diff.is_some() {
            self.handle_diff(event, page.max(1));
            return Repaint::All;
        }
        if let Event::Key(k) = event {
            if k.kind != KeyEventKind::Release && matches!(self.panel, Panel::Editing) {
                match (k.modifiers, k.code) {
                    (KeyModifiers::ALT, KeyCode::Char('w')) if !self.shell_focused() => {
                        if k.kind == KeyEventKind::Press {
                            self.set_wrap(!self.wrap_source);
                        }
                        return Repaint::All;
                    }
                    // Traditional terminals encode Ctrl+backslash as Ctrl+4 (0x1c).
                    (KeyModifiers::CONTROL, KeyCode::Char('\\' | '4')) if !self.shell_focused() => {
                        let open = self.file_panes || self.buffer.split_side().is_none();
                        self.set_current_split(open);
                        return Repaint::All;
                    }
                    (KeyModifiers::CONTROL, KeyCode::Char('l')) if !self.shell_focused() => {
                        if self.file_panes {
                            self.cycle_tab(true);
                            return Repaint::All;
                        }
                        if let Some(side) = self.buffer.split_side() {
                            self.focus_pane(side.other());
                            return Repaint::All;
                        }
                    }
                    (mods, KeyCode::Left | KeyCode::Right)
                        if mods == KeyModifiers::ALT && !self.shell_focused() =>
                    {
                        self.cycle_tab(k.code == KeyCode::Right);
                        return Repaint::All;
                    }
                    (mods, KeyCode::Tab | KeyCode::BackTab)
                        if mods.contains(KeyModifiers::CONTROL) && !self.shell_focused() =>
                    {
                        self.cycle_tab(
                            k.code == KeyCode::Tab && !mods.contains(KeyModifiers::SHIFT),
                        );
                        return Repaint::All;
                    }
                    (
                        KeyModifiers::CONTROL,
                        KeyCode::Char(c @ ('n' | 'o' | 'p' | 'w' | 'q' | 'd')),
                    ) if !self.shell_focused() => {
                        match c {
                            'n' => self.new_tab(),
                            'o' => self.browse(BrowserPurpose::Open),
                            'p' => self.toggle_file_panes(),
                            'w' => self.close_tab(),
                            'd' => self.start_diff(),
                            _ => self.quit_all(),
                        }
                        return Repaint::All;
                    }
                    (KeyModifiers::CONTROL, KeyCode::Char('t')) => {
                        self.toggle_shell();
                        return Repaint::All;
                    }
                    (KeyModifiers::CONTROL, KeyCode::Char('g'))
                        if self.visible_shell().is_some() =>
                    {
                        self.focus_shell(!self.shell_focused());
                        return Repaint::All;
                    }
                    (mods, KeyCode::Left | KeyCode::Right)
                        if mods == (KeyModifiers::ALT | KeyModifiers::SHIFT) =>
                    {
                        let width = usize::from(self.size.0);
                        let current = self.variables_width(width);
                        if current > 0 {
                            let requested = if k.code == KeyCode::Left {
                                current + 1
                            } else {
                                current - 1
                            };
                            self.set_variables_width(width, requested);
                            return Repaint::All;
                        }
                    }
                    (mods, KeyCode::Up | KeyCode::Down)
                        if (mods == KeyModifiers::ALT
                            || mods == (KeyModifiers::ALT | KeyModifiers::SHIFT))
                            && (self.visible_shell().is_some()
                                || self.visible_execution().is_some()) =>
                    {
                        let rows = self.pane_height(self.size.1);
                        let delta = if k.code == KeyCode::Up { 1 } else { -1 };
                        self.set_pane_height(rows.saturating_add_signed(delta));
                        return Repaint::All;
                    }
                    _ => {}
                }
            }
        }
        let paste_shortcut = matches!(event, Event::Key(k)
            if k.kind != KeyEventKind::Release
                && k.modifiers == KeyModifiers::CONTROL
                && k.code == KeyCode::Char('v'));
        if let Some(shell) = self.shell.as_mut().filter(|s| s.pane == ShellPane::Focused) {
            if paste_shortcut {
                let (text, message) = self.clipboard.for_paste(read_clipboard());
                shell.paste_clipboard(&text);
                self.message = message.into();
                return Repaint::Shell;
            }
            let before = shell.screen().display_offset();
            match event {
                Event::Key(k) if k.kind != KeyEventKind::Release => shell.key(k),
                Event::Paste(s) => shell.paste(&s),
                _ => {}
            }
            // Ordinary input is queued for the child. Its PTY echo drives the repaint.
            return if before != shell.screen().display_offset() {
                Repaint::Shell
            } else {
                Repaint::None
            };
        }
        let tab = (self.active, self.tabs.len());
        let revision = self.buffer.revision;
        if !matches!(event, Event::Key(k) if k.kind == KeyEventKind::Release) {
            self.services.cancel_completion();
        }
        let cursor = self.buffer.cursor();
        match event {
            Event::Key(_) if paste_shortcut && self.accepts_paste() => {
                let (text, message) = self.clipboard.for_paste(read_clipboard());
                let doc = &mut self.tabs[self.active];
                doc.paste_text(&text, true);
                doc.message = message.into();
            }
            Event::Key(k) if k.kind != KeyEventKind::Release => self.key(k, page),
            Event::Paste(text) if self.accepts_paste() => self.paste_text(&text, false),
            _ => {}
        }
        if tab == (self.active, self.tabs.len()) {
            let edited = self.buffer.revision != revision;
            if edited {
                let doc = &mut self.tabs[self.active];
                doc.refresh_language();
            }
            if edited || cursor != self.buffer.cursor() || self.mode.vi_command() {
                self.update_signature(edited);
            }
        }
        if self.mode == Mode::ViNormal {
            self.buffer.clamp_vi();
        }
        Repaint::All
    }

    // Only printable keys following a normal insertion in the same input batch.
    // Keep Reedline, grapheme handling and undo semantics, but send the language
    // server only the final revision. No key here depends on page height.
    pub fn type_ahead(&mut self, keys: &[KeyEvent]) {
        let revision = self.buffer.revision;
        for &key in keys {
            debug_assert!(printable(key) && !self.mode.vi_command());
            self.key(key, 1);
        }
        if self.buffer.revision != revision {
            self.tabs[self.active].refresh_language();
            self.update_signature(true);
        }
    }

    pub fn visible_shell(&self) -> Option<&Shell> {
        self.shell.as_ref().filter(|s| {
            s.pane != ShellPane::Hidden
                && self.diff.is_none()
                && !matches!(self.panel, Panel::Help | Panel::Browser(_))
        })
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

    fn hide_shell(&mut self) {
        if let Some(shell) = &mut self.shell {
            shell.pane = ShellPane::Hidden;
        }
    }

    pub fn select_bottom(&mut self, tab: BottomTab) {
        if tab == BottomTab::Terminal {
            if self.visible_shell().is_some() {
                self.focus_shell(true);
            } else {
                self.toggle_shell();
            }
            return;
        }
        self.hide_shell();
        self.focus_output(true);
        self.message.clear();
        if let Some(run) = self.current_execution_mut() {
            if tab == BottomTab::Variables {
                run.show_variables();
            } else {
                run.pane = DebugPane::Output;
            }
        }
    }

    pub fn select_source(&mut self, anchor: usize, head: usize) {
        self.focus_shell(false);
        self.focus_output(false);
        self.finish_visual(false);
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

    pub fn follow_output_error(&mut self, at: Location) {
        self.follow_output_path(PathBuf::from(&at.source), Some(at));
    }

    pub fn open_output_file(&mut self, path: PathBuf) {
        self.follow_output_path(path, None);
    }

    fn follow_output_path(&mut self, path: PathBuf, diagnostic: Option<Location>) {
        let owner = self.execution_tab();
        let Some(run) = self.current_execution() else {
            return;
        };
        let finished = !run.active();
        let tab_count = self.tabs.len();
        let target = if diagnostic
            .as_ref()
            .is_some_and(|at| at.source == run.entry || at.source == crate::execution::MEMORY_ENTRY)
        {
            owner
        } else {
            let root = Path::new(&run.entry).parent().unwrap_or(Path::new("."));
            match self.load_tabs(vec![root.join(&path)], true) {
                Ok(index) => index,
                Err(err) => {
                    self.message = err.to_string();
                    return;
                }
            }
        };
        let doc = &self.tabs[target];
        if !matches!(doc.panel, Panel::Editing)
            || doc.debug_owner.is_some()
            || target != owner && doc.execution.as_deref().is_some_and(Execution::active)
        {
            self.message = format!("Source tab already in use: {}", path.display());
            return;
        }
        if diagnostic.is_none() && doc.buffer.text().contains('\0') {
            self.tabs.truncate(tab_count);
            self.message = format!("Not a text file: {}", path.display());
            return;
        }
        if let Some(at) = diagnostic
            .as_ref()
            .filter(|at| at.line as usize > doc.buffer.rows())
        {
            self.tabs.truncate(tab_count);
            self.message = format!("Line {} no longer exists in {}", at.line, at.source);
            return;
        }
        // Keep independent results on existing tabs. Never transfer an active run.
        let show_owner = finished && doc.execution.is_none();
        if target != self.active {
            self.focus_output(false);
            self.select_tab(target);
        }
        self.focus_output(false);
        if let Some(at) = &diagnostic {
            self.finish_visual(false);
            self.reset_pending_input();
            self.found = None;
            self.buffer.go_to_source(at.line, at.column);
            if self.mode == Mode::ViNormal {
                self.buffer.clamp_vi();
            }
        } else {
            self.message = format!("Opened {}", path.display());
        }
        self.output_jump = Some(OutputJump {
            owner: if show_owner { owner } else { target },
            at: diagnostic,
            revision: self.buffer.revision,
        });
    }

    pub fn copy_output_text(&mut self, text: String, pane: &str, image: Option<PathBuf>) {
        if image.is_some() {
            self.focus_shell(false);
        }
        if let Some(run) = self.current_execution_mut() {
            run.images.selected = image;
        }
        self.clipboard = Clipboard::Output(text);
        self.clipboard_pending = true;
        self.message = format!("{pane} selection copied");
    }

    pub fn take_system_copy(&mut self) -> Option<Cow<'_, str>> {
        mem::take(&mut self.clipboard_pending).then(|| self.clipboard.plain_text())
    }

    fn copy_source_range(&mut self, range: Range<usize>) {
        self.clipboard = Clipboard::Text(crate::clipboard::source_text(self.buffer.text(), range));
        self.clipboard_pending = true;
    }

    pub fn copy_source_selection(&mut self) -> bool {
        let Some(range) = self.buffer.selection() else {
            return false;
        };
        self.copy_source_range(range);
        self.message = "Copied".into();
        true
    }

    pub fn variables_width(&self, width: usize) -> usize {
        if width < 3
            || !self.variables_right
            || !self.visible_execution().is_some_and(|run| {
                (run.kind == Kind::Debug && run.active())
                    || (run.focused
                        && run.can_evaluate()
                        && (run.pane == DebugPane::Variables || run.inspector().is_some()))
            })
        {
            return 0;
        }
        Self::fit_variables_width(width, self.preferred_variables_cols.unwrap_or(width / 3))
    }

    fn fit_variables_width(width: usize, requested: usize) -> usize {
        // Preserve usable space on either side of the one-column divider.
        let minimum = 12.min(width / 3);
        requested.clamp(minimum, width.saturating_sub(1 + minimum))
    }

    pub fn set_variables_width(&mut self, width: usize, requested: usize) {
        let columns = Self::fit_variables_width(width, requested);
        if columns != self.variables_width(width) {
            self.preferred_variables_cols = Some(columns);
        }
    }

    fn fitted_height(&self, window_height: u16, preferred: Option<usize>) -> usize {
        let body = self.body_rows(window_height).len();
        // Keep the same divider and PTY size when switching tabs.
        if self.visible_execution().is_some() {
            crate::execution::pane_height(body, preferred)
        } else {
            shell::pane_height(body, preferred)
        }
    }

    pub fn pane_height(&self, window_height: u16) -> usize {
        self.fitted_height(window_height, self.preferred_bottom_rows)
    }

    pub fn pane_preference(&self) -> Option<usize> {
        self.preferred_bottom_rows
    }

    pub fn set_pane_height(&mut self, requested: usize) {
        let rows = self.fitted_height(self.size.1, Some(requested));
        if rows != self.pane_height(self.size.1) {
            self.set_pane_preference(Some(rows));
        }
    }

    pub fn set_pane_preference(&mut self, preferred: Option<usize>) {
        if self.preferred_bottom_rows != preferred {
            self.preferred_bottom_rows = preferred;
            self.resize(self.size);
        }
    }

    fn shell_content_size(&self) -> (u16, u16) {
        (
            self.size.0,
            self.pane_height(self.size.1).saturating_sub(1) as u16,
        )
    }

    pub fn resize(&mut self, size: (u16, u16)) {
        self.size = size;
        if let Some(diff) = &mut self.diff {
            diff.fit(Diff::page(size.1));
            diff.pan(0, size.0, self.show_line_numbers);
        }
        let content_size = self.shell_content_size();
        if let Some(shell) = &mut self.shell {
            if let Err(e) = shell.resize(content_size) {
                self.shell = None;
                self.message = format!("Terminal resize failed: {e}");
            }
        }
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

    pub fn open_browser_entry(&mut self, include_marked: bool) {
        self.message.clear();
        if let Panel::Browser(browser) = &mut self.panel {
            let purpose = browser.purpose;
            if let Some(selection) = browser.activate(include_marked) {
                let result = match selection {
                    browser::Selection::Open(paths, must_exist) => {
                        self.open_paths(paths, must_exist, purpose)
                    }
                    browser::Selection::Compare(path) => self.compare_path(path),
                };
                if let Err(error) = result {
                    self.message = error.to_string();
                }
            }
        }
    }

    fn save(&mut self, path: Option<PathBuf>, then: Option<Action>) {
        let Some(path) = path.or_else(|| self.file.path.clone()) else {
            self.prompt(PromptKind::SaveAs(then), String::new());
            return;
        };
        let previous_path = self.file.path.clone();
        let result = self.check_save_path(&path).and_then(|()| {
            let doc = &mut self.tabs[self.active];
            doc.file.save(path.clone(), doc.buffer.text())?;
            if previous_path.as_ref() != Some(&path) {
                doc.language_override = None;
                doc.configure_language();
            }
            doc.services.saved();
            Ok(())
        });
        match result {
            Ok(()) => {
                if let Some(old) =
                    previous_path.filter(|old| old != &path && path_key(old) != path_key(&path))
                {
                    self.sync_module_breakpoints(&old, &BTreeSet::new());
                }
                self.sync_current_breakpoints();
                self.message = format!("Saved {}", path.display());
                if let Some(action) = then {
                    self.finish(action)
                }
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidData => self.message = format!("Save: {e}"),
            Err(e) => self.message = format!("Save {}: {e}", path.display()),
        }
    }

    pub fn poll_interval(&self) -> Option<Duration> {
        let mut runs = self.tabs.iter().filter_map(|doc| doc.execution.as_deref());
        if self.shell.is_some()
            || runs.clone().any(Execution::needs_poll)
            || self
                .tabs
                .iter()
                .any(|doc| doc.syntax_check.is_some() || doc.services.pending())
        {
            Some(Duration::from_millis(30))
        } else {
            runs.any(|run| run.images.busy())
                .then_some(Duration::from_millis(250))
        }
    }

    fn detach_debug_module(&mut self, owner: usize) {
        for doc in &mut self.tabs {
            if doc.debug_owner == Some(owner) {
                doc.debug_owner = None;
            }
        }
    }

    fn follow_debug_stop(&mut self, owner: usize) {
        let foreground = self.execution_tab() == owner
            && matches!(self.panel, Panel::Editing)
            && self.diff.is_none();
        self.detach_debug_module(owner);
        if !foreground {
            return;
        }
        self.output_jump = None;
        let Some(run) = self.tabs[owner].execution.as_deref() else {
            return;
        };
        let at = match &run.state {
            State::Paused(p) if p.at.source != run.entry => p.at.clone(),
            _ => {
                self.select_tab(owner);
                return;
            }
        };
        let module = match self.load_tabs(vec![PathBuf::from(&at.source)], true) {
            Ok(tab) => tab,
            Err(err) => {
                self.select_tab(owner);
                self.message = err.to_string();
                return;
            }
        };
        let doc = &mut self.tabs[module];
        if doc.dirty() {
            self.select_tab(owner);
            self.message = format!(
                "Module has unsaved changes. Save and restart debugging: {}",
                at.source
            );
            return;
        }
        if module == owner
            || doc.debug_owner.is_some()
            || doc.execution.as_deref().is_some_and(Execution::active)
            || !matches!(doc.panel, Panel::Editing)
        {
            self.select_tab(owner);
            self.message = format!("Module tab already in use: {}", at.source);
            return;
        }
        doc.reset_pending_input();
        doc.finish_visual(true);
        doc.debug_owner = Some(owner);
        doc.buffer.go_to_source(at.line, at.column);
        self.select_tab(module);
    }

    pub fn poll_execution(&mut self) -> bool {
        let mut redraw = false;
        let mut stops = Vec::new();
        let owner = self.execution_tab();
        let terminal_visible = self.visible_shell().is_some();
        for (index, doc) in self.tabs.iter_mut().enumerate() {
            redraw |= doc.poll_check() && index == self.active;
            doc.services.connect(
                &mut self.propertee_lsp,
                self.runtime.as_deref(),
                &doc.buffer,
            );
            redraw |= doc.poll_services()
                && (index == self.active || self.file_panes || self.diff.is_some());
            let Some(run) = &mut doc.execution else {
                continue;
            };
            let was_positioned = run.location().is_some();
            let was_active = run.active();
            let was_running = matches!(run.state, State::Running);
            if run.poll() {
                if !was_positioned && run.focused && doc.execution_revision == doc.buffer.revision {
                    if let Some(at) = run.entry_location() {
                        doc.buffer.go_to_source(at.line, at.column);
                    }
                }
                if run.kind == Kind::Debug
                    && was_active
                    && (!run.active() || !was_positioned && matches!(run.state, State::Paused(_)))
                {
                    stops.push(index);
                }
                // Keep collecting a hidden log without repainting the terminal
                // for every line. Stops and state changes still update the UI.
                let hidden_log = was_running
                    && matches!(run.state, State::Running)
                    && (terminal_visible
                        || (run.pane == DebugPane::Variables && !self.variables_right));
                redraw |= !hidden_log && (index == owner || self.file_panes) && self.diff.is_none();
            }
            if let Some(message) = run.images.poll_error() {
                doc.message = message;
                redraw |= index == owner && self.diff.is_none();
            }
        }
        if matches!(self.panel, Panel::Prompt(PromptKind::Evaluate(_), _))
            && !self
                .current_execution()
                .is_some_and(Execution::can_evaluate)
        {
            self.panel = Panel::Editing;
        }
        for index in stops {
            self.follow_debug_stop(index);
        }
        if let Some((at, target)) = self.services.definition.take() {
            self.finish_definition(at, target);
            redraw = true;
        }
        redraw
    }

    fn submit(&mut self, kind: PromptKind, input: Input) {
        match kind {
            PromptKind::Evaluate(_) => {
                if let Some(run) = self.current_execution_mut() {
                    if run.evaluate(&input.value) {
                        run.pane = DebugPane::Output;
                        self.prompt_evaluate();
                    } else {
                        self.panel = Panel::Prompt(kind, input);
                    }
                }
            }
            PromptKind::Find { forward } => {
                if !input.value.is_empty() {
                    self.search = input.value
                }
                self.search_forward = forward;
                self.search(forward, true, 1);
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
                let len = source.len();
                if let Some(at) = source.find(&needle) {
                    let result = source.replace(&needle, &input.value);
                    self.buffer.replace(0..len, &result, at + input.value.len());
                }
                self.message = format!("Replaced {count} matches");
            }
            PromptKind::SaveAs(then) if !input.value.is_empty() => {
                self.save(Some(input.value.into()), then)
            }
            _ => self.message = "A file name is required".into(),
        }
    }

    fn set_wrap(&mut self, wrap: bool) {
        self.wrap_source = wrap;
        self.message = if wrap {
            "Line wrap on"
        } else {
            "Line wrap off"
        }
        .into();
    }

    fn set_line_numbers(&mut self, show: bool) {
        self.show_line_numbers = show;
        if let Some(diff) = &mut self.diff {
            diff.pan(0, self.size.0, show);
        }
    }

    fn command(&mut self, input: &str) {
        let (cmd, arg) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
        let arg = arg.trim_start();
        match (cmd, arg) {
            ("set", "wrap") => self.set_wrap(true),
            ("set", "nowrap") => self.set_wrap(false),
            ("set", "wrap!") => self.set_wrap(!self.wrap_source),
            ("set", "number" | "nu") => self.set_line_numbers(true),
            ("set", "nonumber" | "nonu") => self.set_line_numbers(false),
            ("set", "number!" | "nu!") => self.set_line_numbers(!self.show_line_numbers),
            ("filetype", "") => self.request_file_action(FileAction::FileType),
            ("encoding", "") => self.request_file_action(FileAction::Encoding),
            ("set", option)
                if option.starts_with("fenc=") || option.starts_with("fileencoding=") =>
            {
                self.set_encoding_name(option.split_once('=').unwrap().1);
            }
            ("set", option) if option.starts_with("ft=") || option.starts_with("filetype=") => {
                self.set_file_type_name(option.split_once('=').unwrap().1);
            }
            ("w", "") => self.save(None, None),
            ("w", path) => self.save(Some(path.into()), None),
            ("q", "") => self.close_tab(),
            ("q!", "") => self.finish(Action::Close),
            ("wq", "") => self.save(None, Some(Action::Close)),
            ("e", "") => self.browse(BrowserPurpose::Open),
            ("vsplit" | "vs", "") => self.set_current_split(true),
            ("e" | "vsplit" | "vs", path) => {
                let purpose = if cmd == "e" {
                    BrowserPurpose::Open
                } else {
                    BrowserPurpose::Split
                };
                if let Err(error) = self.open_paths(vec![path.into()], false, purpose) {
                    self.message = error.to_string();
                }
            }
            ("tabn" | "tabnext", "") => self.cycle_tab(true),
            ("tabp" | "tabprevious", "") => self.cycle_tab(false),
            ("tabnew", "") => self.new_tab(),
            ("only", "") => self.set_current_split(false),
            ("diff", "") => self.start_diff(),
            ("diff", path) => {
                if let Err(error) = self.compare_path(path.into()) {
                    self.message = error.to_string();
                }
            }
            ("format", "") => self.request_file_action(FileAction::Format),
            ("check", "") => self.request_file_action(FileAction::Check),
            ("comment", "") => self.comment_lines(LineComment::Add),
            ("uncomment", "") => self.comment_lines(LineComment::Remove),
            ("terminal", "") => self.toggle_shell(),
            ("run", "") => self.launch_default(Kind::Run),
            ("debug", "") => self.launch_default(Kind::Debug),
            ("break", "") => self.breakpoint(),
            ("help", "") => self.panel = Panel::Help,
            ("", "") => {}
            _ => self.message = format!("Unknown command: {input}"),
        }
    }

    fn copy(&mut self, cut: bool, count: usize) {
        if self.copy_source_selection() {
            if cut {
                self.buffer.delete(false);
                self.message = "Cut".into();
            }
        } else {
            self.copy_lines(
                self.buffer.row(),
                count,
                if cut {
                    Operator::Delete
                } else {
                    Operator::Yank
                },
                true,
            );
        }
    }

    fn copy_lines(&mut self, row: usize, count: usize, op: Operator, to_system: bool) {
        let doc = &mut self.tabs[self.active];
        let b = &mut doc.buffer;
        let tail = b.rows() - 1;
        // From a real line, the empty row after a final EOL is a terminator.
        let limit = if row < tail && b.start(tail) == b.text().len() {
            tail - 1
        } else {
            tail
        };
        let last = row.saturating_add(count - 1).min(limit);
        let start = b.start(row);
        let separator = if to_system && last + 1 < b.rows() {
            &b.text()[b.end(last)..b.start(last + 1)]
        } else if row > 0 {
            &b.text()[b.end(row - 1)..start]
        } else {
            b.newline()
        };
        let range = start..b.end(last);
        self.clipboard_pending = to_system;
        self.clipboard = Clipboard::Lines {
            text: if to_system {
                crate::clipboard::source_text(b.text(), range)
            } else {
                b.text()[range].to_owned()
            },
            separator: separator.to_owned(),
        };
        if op == Operator::Change {
            b.replace(start..b.end(last), "", start);
        } else if op == Operator::Delete {
            let range = if last + 1 < b.rows() {
                start..b.start(last + 1)
            } else {
                b.previous(start)..b.text().len()
            };
            let cursor = if doc.mode == Mode::ViNormal && row > 0 && range.end == b.text().len() {
                b.start(row - 1)
            } else {
                range.start
            };
            b.replace(range, "", cursor);
        }
        doc.message = if op == Operator::Yank {
            "Copied"
        } else {
            "Cut"
        }
        .into();
    }

    fn paste_register(&mut self, count: usize, before: bool) {
        let doc = &mut self.tabs[self.active];
        let b = &mut doc.buffer;
        let line_put = matches!(self.clipboard, Clipboard::Lines { .. }) && b.selection().is_none();
        let eol = match &self.clipboard {
            Clipboard::Lines { separator, .. } if doc.mode == Mode::ViNormal && b.rows() == 1 => {
                separator.as_str()
            }
            _ => b.newline(),
        };
        let mut value = match &self.clipboard {
            Clipboard::Text(s) if s.is_empty() => {
                doc.message = "Clipboard is empty".into();
                return;
            }
            Clipboard::Lines { text, .. } if line_put && before => {
                Cow::Owned(format!("{text}{eol}"))
            }
            Clipboard::Lines { text, .. } if line_put => Cow::Owned(format!("{eol}{text}")),
            Clipboard::Output(s) if eol != "\n" => Cow::Owned(s.replace('\n', eol)),
            Clipboard::Text(s) | Clipboard::Output(s) | Clipboard::Lines { text: s, .. } => {
                Cow::Borrowed(s.as_str())
            }
        };
        if count > 1 && !value.is_empty() {
            let mut repeated = String::new();
            if repeated
                .try_reserve_exact(value.len().saturating_mul(count))
                .is_err()
            {
                doc.message = "Repeated paste is too large".into();
                return;
            }
            for _ in 0..count {
                repeated.push_str(&value);
            }
            value = Cow::Owned(repeated);
        }
        if line_put {
            let at = if before {
                b.start(b.row())
            } else {
                b.end(b.row())
            };
            let caret = if before { at } else { at + eol.len() };
            b.replace(at..at, &value, caret);
        } else {
            let vi_text =
                doc.mode == Mode::ViNormal && !matches!(self.clipboard, Clipboard::Lines { .. });
            let range = if vi_text && !before && b.selection().is_none() {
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
        if !printable(k) || self.mode.vi_command() {
            self.buffer.end_typing();
        }
        match mem::replace(&mut self.panel, Panel::Editing) {
            Panel::Help => return,
            Panel::FileMenu(prompt) => return self.file_menu_key(prompt, k.code),
            Panel::Browser(mut browser) => {
                self.message.clear();
                match k.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => {
                        self.panel = Panel::Browser(browser);
                        self.open_browser_entry(true);
                    }
                    _ => {
                        browser.key(k, page.saturating_sub(1).max(1));
                        self.panel = Panel::Browser(browser);
                    }
                }
                return;
            }
            Panel::Confirm(action) => {
                match k.code {
                    KeyCode::Char('s' | 'S') => self.save(None, Some(action)),
                    KeyCode::Char('d' | 'D') => self.finish(action),
                    KeyCode::Esc | KeyCode::Char('c' | 'C') => {}
                    _ => self.panel = Panel::Confirm(action),
                }
                return;
            }
            Panel::Arguments(mut prompt) => {
                self.message.clear();
                match k.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => self.submit_arguments(prompt),
                    _ => {
                        prompt.key(k, &self.argument_history.entries);
                        self.panel = Panel::Arguments(prompt);
                    }
                }
                return;
            }
            Panel::Prompt(mut kind, mut input) => {
                if let PromptKind::Evaluate(recall) = &mut kind {
                    self.message.clear();
                    let Some(run) = self.current_execution_mut() else {
                        return;
                    };
                    if k.code == KeyCode::F(12) {
                        self.execution_key(k, page);
                        return;
                    }
                    recall.navigate(k.code, &run.eval_history, &mut input);
                }
                match k.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => self.submit(kind, input),
                    _ => {
                        input.edit(k);
                        self.panel = Panel::Prompt(kind, input);
                    }
                }
                return;
            }
            Panel::Editing => {
                if k.modifiers == KeyModifiers::CONTROL && matches!(k.code, KeyCode::F(7 | 8)) {
                    if k.kind == KeyEventKind::Press {
                        let kind = if k.code == KeyCode::F(7) {
                            Kind::Run
                        } else {
                            Kind::Debug
                        };
                        self.prompt_arguments(kind);
                    }
                    return;
                }
                if ctrl
                    && k.code == KeyCode::Char('c')
                    && self.focused_execution().is_some()
                    && self.copy_source_selection()
                {
                    return;
                }
                if self.execution_key(k, page) {
                    return;
                }
            }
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
        if k.modifiers == KeyModifiers::ALT && self.language() == Language::ProperTee {
            match k.code {
                KeyCode::Char('h') => {
                    self.show_hover(self.symbol_at_cursor());
                    return;
                }
                KeyCode::Char('g') => {
                    self.follow_definition(self.symbol_at_cursor());
                    return;
                }
                _ => {}
            }
        }
        if self.mode != Mode::Standard && self.vi_key(k, page) {
            return;
        }
        // Shift extends a selected word from the boundary after its final grapheme.
        if shift
            && matches!(
                k.code,
                KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::PageUp
                    | KeyCode::PageDown
            )
        {
            self.buffer.end_inclusive_selection(true);
        }
        if ctrl {
            let doc = &mut self.tabs[self.active];
            match k.code {
                KeyCode::Char('s') => self.save(None, None),
                KeyCode::Char('f') => {
                    self.prompt(PromptKind::Find { forward: true }, String::new())
                }
                KeyCode::Char('k') => self.request_file_action(FileAction::Check),
                KeyCode::Char('e') => self.request_file_action(FileAction::Encoding),
                // Legacy terminals send Ctrl+/ as 0x1f, which crossterm decodes as Ctrl+7.
                KeyCode::Char('/' | '_' | '7') => doc.comment_lines(LineComment::Toggle),
                KeyCode::Char('h') => self.prompt(PromptKind::ReplaceFind, String::new()),
                KeyCode::Char('z') => doc.buffer.undo(1),
                KeyCode::Char('y' | 'r') => doc.buffer.redo(1),
                KeyCode::Char('c') => self.copy(false, 1),
                KeyCode::Char('x') => self.copy(true, 1),
                KeyCode::Char('a') if doc.mode != Mode::ViNormal => {
                    doc.buffer.go(0, false);
                    doc.buffer.go(doc.buffer.text().len(), true);
                }
                KeyCode::Char(' ' | '@') | KeyCode::Null if doc.mode != Mode::ViNormal => {
                    self.complete(false)
                }
                KeyCode::Home => doc.buffer.go(0, shift),
                KeyCode::End => doc.buffer.go(doc.buffer.text().len(), shift),
                KeyCode::Left => doc.buffer.go(doc.buffer.word(false, 1), shift),
                KeyCode::Right => doc.buffer.go(doc.buffer.word(true, 1), shift),
                _ => {}
            }
            return;
        }
        // Terminals can report Alt+? as the character itself or as Alt+Shift+/.
        let alt_help = k.modifiers.difference(KeyModifiers::SHIFT) == KeyModifiers::ALT
            && (k.code == KeyCode::Char('?') || shift && k.code == KeyCode::Char('/'));
        if k.code == KeyCode::F(1) || alt_help {
            self.panel = Panel::Help;
            return;
        }
        let doc = &mut self.tabs[self.active];
        let b = &mut doc.buffer;
        match k.code {
            KeyCode::F(2) => {
                doc.mode = if doc.mode == Mode::Standard {
                    Mode::ViNormal
                } else {
                    Mode::Standard
                };
                doc.vi.reset(doc.mode);
                b.go(b.cursor(), false);
            }
            KeyCode::F(3) => self.search(!shift, false, 1),
            KeyCode::F(4) => self.request_file_action(FileAction::Format),
            KeyCode::F(5) => self.prompt(PromptKind::ReplaceFind, String::new()),
            KeyCode::F(6) => self.prompt(PromptKind::SaveAs(None), String::new()),
            KeyCode::F(7) => self.launch_default(Kind::Run),
            KeyCode::F(8) => self.launch_default(Kind::Debug),
            KeyCode::F(9) => self.breakpoint(),
            KeyCode::Char('F' | 'f')
                if k.modifiers.contains(KeyModifiers::ALT)
                    && (shift || k.code == KeyCode::Char('F')) =>
            {
                self.request_file_action(FileAction::Format)
            }
            KeyCode::Up => b.vertical_screen(-1, shift),
            KeyCode::Down => b.vertical_screen(1, shift),
            KeyCode::PageUp => b.vertical_screen(-(page as isize), shift),
            KeyCode::PageDown => b.vertical_screen(page as isize, shift),
            KeyCode::Home => b.go(b.start(b.row()), shift),
            KeyCode::End => b.go(b.end(b.row()), shift),
            KeyCode::Left | KeyCode::Right if doc.mode != Mode::ViNormal => {
                b.horizontal(k.code == KeyCode::Right, shift)
            }
            KeyCode::Esc => {
                doc.signature = None;
                doc.services.cancel_signature();
                b.go(b.cursor(), false);
            }
            _ if doc.mode == Mode::ViNormal => {}
            KeyCode::Tab if shift => b.indent_lines(true),
            KeyCode::Tab => self.complete(true),
            KeyCode::BackTab => b.indent_lines(true),
            KeyCode::Enter => doc.insert_newline(),
            KeyCode::Backspace => b.delete(true),
            KeyCode::Delete => b.delete(false),
            KeyCode::Char(c) if printable(k) => b.type_char(c),
            _ => {}
        }
    }
}
