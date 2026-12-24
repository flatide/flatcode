//! Optional external editor tools. Only the matching buffer revision can
//! receive a completion, diagnostic or formatting edit.
use super::{Buffer, Document, Editor, Highlighting, Language, Panel, ScriptFile};
use crate::language::lsp::{actions, Action};
use crate::language::{apply_format, lsp};
use crate::runtime::formatter;
use propertee_core::value::Value;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

// Give each unsaved document a distinct URI rooted at the working directory.
// This path is only a hint for language tools. It is never a save destination.
fn untitled_path(language: Language) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!(
        ".flatcode-untitled-{}-{id}.{}",
        std::process::id(),
        language.extension()
    );
    std::env::current_dir().unwrap_or_default().join(name)
}

struct CompletionRequest {
    cursor: usize,
    indent: bool,
    // The local lexer knows which identifier to replace and whether the
    // user is completing a module member (hide private names only there).
    propertee: Option<(Range<usize>, bool)>,
}

#[derive(Default)]
pub struct Services {
    pub(super) path: Option<PathBuf>,
    lsp: Option<lsp::Lsp>,
    propertee: bool,
    connect_on_poll: bool,
    completing: Option<CompletionRequest>,
    signature_received: bool,
    saved_before_open: bool,
    pub(super) call: Option<(usize, usize)>,
    pub diagnostic: Option<String>,
    pub(super) definition: Option<(usize, Option<actions::Target>)>,
    hover: Option<(usize, String)>,
    formatter: Option<formatter::Format>,
}

impl Services {
    pub(super) fn action(&mut self, action: Action) -> bool {
        self.propertee && self.lsp.as_mut().is_some_and(|c| c.action(action))
    }

    pub(super) fn cancel_action(&mut self) {
        self.hover = None;
        self.definition = None;
        if let Some(client) = &mut self.lsp {
            client.cancel_action();
        }
    }

    pub(super) fn cancel_definition(&mut self) {
        self.definition = None;
        if let Some(client) = &mut self.lsp {
            client.cancel_definition();
        }
    }

    pub(super) fn new(file: &ScriptFile, buffer: &Buffer, language: Language) -> Self {
        let mut tools = Self {
            path: file
                .path
                .clone()
                .or_else(|| (language != Language::Plain).then(|| untitled_path(language))),
            ..Self::default()
        };
        if let Some(path) = tools.path.as_deref() {
            if language == Language::ProperTee {
                // The editor selects the runtime after restoring its documents.
                tools.propertee = true;
                tools.connect_on_poll = true;
                return tools;
            }
            match lsp::Lsp::start(language, path, buffer.text(), buffer.revision) {
                Ok(client) => tools.lsp = client,
                Err(e) => tools.diagnostic = Some(format!("LSP: {e}")),
            }
        }
        tools
    }

    pub(super) fn connect(
        &mut self,
        server: &mut lsp::ProperTee,
        runtime: Option<&std::path::Path>,
        buffer: &Buffer,
    ) {
        if !std::mem::take(&mut self.connect_on_poll) {
            return;
        }
        if let Some(path) = self.path.as_deref() {
            match server.open(runtime, path, buffer.text(), buffer.revision) {
                Ok(client) => {
                    self.lsp = client;
                    if std::mem::take(&mut self.saved_before_open) {
                        self.saved();
                    }
                }
                Err(e) => self.diagnostic = Some(format!("LSP: {e}")),
            }
        }
    }

    pub(super) fn has_propertee(&self) -> bool {
        self.propertee && self.lsp.is_some()
    }

    pub fn propertee_status(&self) -> Option<String> {
        self.propertee.then(|| match &self.lsp {
            Some(client) => client.action_summary(),
            None if self.connect_on_poll => "ProperTee LSP connecting".into(),
            None => "ProperTee | Built-in tools".into(),
        })
    }

    pub(super) fn saved(&mut self) {
        if let Some(client) = &mut self.lsp {
            client.saved();
        } else if self.connect_on_poll {
            self.saved_before_open = true;
        }
    }

    pub(super) fn request_signature(
        &mut self,
        context: Option<(usize, usize)>,
        cursor: usize,
    ) -> bool {
        if self.signature_received && self.call == context {
            return true;
        }
        self.signature_received = false;
        self.call = context;
        if let Some(client) = &mut self.lsp {
            client.signature_at(context.map(|(open, argument)| (cursor, open, argument)));
        }
        false
    }

    pub(super) fn cancel_signature(&mut self) {
        self.request_signature(None, 0);
    }

    pub(super) fn pending(&self) -> bool {
        self.connect_on_poll
            || self.formatter.is_some()
            || self.lsp.as_ref().is_some_and(lsp::Lsp::is_pending)
    }

    pub(super) fn complete(
        &mut self,
        buffer: &Buffer,
        syntax: Option<&Highlighting>,
        indent: bool,
    ) -> bool {
        let Some(client) = &mut self.lsp else {
            return false;
        };
        let cursor = buffer.cursor();
        let propertee = if let Some(Highlighting::ProperTee(syntax)) = syntax {
            let Some((range, alias)) = syntax.completion_context(buffer.text(), cursor) else {
                return false;
            };
            Some((range, alias.is_some()))
        } else {
            None
        };
        if !client.complete(buffer.text(), cursor, buffer.revision) {
            return false;
        }
        self.completing = Some(CompletionRequest {
            cursor,
            indent,
            propertee,
        });
        true
    }

    pub(super) fn cancel_completion(&mut self) {
        self.completing = None;
        if let Some(client) = &mut self.lsp {
            client.cancel_completion();
        }
    }

    pub(super) fn cancel_format(&mut self) {
        self.formatter = None;
    }
}

impl Editor {
    pub(super) fn symbol_at_cursor(&self) -> usize {
        let cursor = self.buffer.cursor();
        if self
            .propertee()
            .is_some_and(|s| s.symbol_range(self.buffer.text(), cursor).is_none())
        {
            self.buffer.previous(cursor)
        } else {
            cursor
        }
    }

    pub fn show_hover(&mut self, at: usize) {
        let doc = &mut self.tabs[self.active];
        if doc.language() != Language::ProperTee
            || doc
                .propertee()
                .and_then(|s| s.symbol_range(doc.buffer.text(), at))
                .is_none()
        {
            return;
        }
        doc.services.hover = None;
        if !doc.services.action(Action::Hover(at)) {
            doc.hover_local(at);
        }
    }

    pub fn clear_hover(&mut self) -> bool {
        let services = &mut self.services;
        let pending = services.lsp.as_mut().is_some_and(lsp::Lsp::cancel_hover);
        services.hover.take().is_some() || pending
    }

    pub fn hover(&self) -> Option<(usize, &str)> {
        self.services
            .hover
            .as_ref()
            .map(|(at, text)| (*at, text.as_str()))
    }
}

impl Document {
    // Keep a virtual language-server filename out of the one-line message area.
    pub(super) fn tool_message(&self, message: String) -> String {
        if let (None, Some(path)) = (&self.file.path, &self.services.path) {
            return message.replace(path.to_string_lossy().as_ref(), "[untitled]");
        }
        message
    }

    fn hover_local(&mut self, at: usize) {
        let text = self.propertee().and_then(|syntax| {
            let korean = ["LC_ALL", "LC_MESSAGES", "LANG"]
                .into_iter()
                .find_map(|key| std::env::var(key).ok().filter(|s| !s.is_empty()))
                .is_some_and(|s| s.to_ascii_lowercase().starts_with("ko"));
            syntax.local_hover(
                self.buffer.text(),
                at,
                self.services.path.as_deref(),
                korean,
            )
        });
        self.services.hover = text.map(|s| (at, s));
    }

    fn finish_action(&mut self, action: Action, result: Option<&Value>) {
        // A successful null reply can mean a symbol was deleted in an unsaved
        // module. Only consult disk when the service itself was unavailable.
        match (action, result) {
            (Action::Definition(at), None) => self.services.definition = Some((at, None)),
            (Action::Definition(at), Some(_)) => {
                if let Some(target) = actions::definition(result) {
                    self.services.definition = Some((at, Some(target)));
                } else {
                    self.message = "No definition found".into();
                }
            }
            (Action::Hover(at), None) => self.hover_local(at),
            (Action::Hover(at), Some(_)) => {
                self.services.hover = actions::hover(result).map(|text| (at, text));
            }
            (Action::Format, None) => self.format_local(),
            (Action::Format, Some(Value::Null)) => {
                // Keep a useful lexical error location without applying local edits.
                self.message = crate::language::propertee_layout(&self.buffer)
                    .err()
                    .unwrap_or_else(|| {
                        "Format stopped: language server declined formatting".into()
                    });
            }
            (Action::Format, Some(_)) => {
                if let Some(formatted) = actions::format(self.buffer.text(), result) {
                    let applied =
                        crate::language::apply_propertee_format(&mut self.buffer, &formatted);
                    self.report_format(applied);
                } else {
                    self.message = "Format stopped: invalid language server edits".into();
                }
            }
        }
    }

    pub(super) fn configure_language(&mut self) {
        let language = self.language();
        self.syntax = Highlighting::for_language(language, self.buffer.text());
        self.services = Services::new(&self.file, &self.buffer, language);
        self.syntax_check = None;
        self.completion = None;
        self.signature = None;
    }

    pub(super) fn refresh_language(&mut self) {
        self.services.cancel_action();
        // An extensionless file can gain or lose a Bash shebang during editing.
        if self.syntax.is_none() != (self.language() == Language::Plain) {
            self.configure_language();
        } else if let Some(syntax) = &mut self.syntax {
            // The client still holds the text for the previous token ranges.
            let previous = self.services.lsp.as_ref().map(lsp::Lsp::source);
            syntax.refresh(self.buffer.text(), previous);
        }
        self.found = None;
        self.services.cancel_format();
        self.services.cancel_completion();
        if let Some(client) = &mut self.services.lsp {
            self.services.diagnostic = None;
            client.change(self.buffer.text(), self.buffer.revision);
        }
    }

    pub(super) fn start_formatter(&mut self) {
        self.services.cancel_format();
        let Some(path) = self.services.path.as_deref() else {
            return;
        };
        match formatter::Format::start(
            self.language(),
            path,
            self.buffer.text(),
            self.buffer.revision,
        ) {
            Ok(job) => {
                self.services.formatter = Some(job);
                self.message = "Formatting…".into();
            }
            Err(e) => self.message = self.tool_message(e.to_string()),
        }
    }

    fn poll_formatter(&mut self) -> bool {
        let Some(job) = &mut self.services.formatter else {
            return false;
        };
        if self.buffer.revision != job.revision || self.services.path.as_ref() != Some(&job.path) {
            self.services.cancel_format();
            return false;
        }
        let result = job.poll();
        if matches!(result, Ok(None)) {
            return false;
        }
        self.services.cancel_format();
        match result {
            Ok(Some(text)) if apply_format(&mut self.buffer, &text) => {
                self.message = "Formatted".into();
                self.completion = None;
                self.refresh_language();
            }
            Ok(_) => self.message = "Already formatted".into(),
            Err(e) => self.message = self.tool_message(e.to_string()),
        }
        true
    }

    fn can_complete_at(&self, cursor: usize) -> bool {
        cursor == self.buffer.cursor()
            && self.buffer.selection().is_none()
            && matches!(self.panel, Panel::Editing)
    }

    pub(super) fn poll_services(&mut self) -> bool {
        let redraw = self.poll_formatter();
        let Some(event) = self.services.lsp.as_mut().and_then(lsp::Lsp::poll) else {
            return redraw;
        };
        let revision = self.buffer.revision;
        match event {
            lsp::Event::Action(rev, action, result) if rev == revision => {
                self.finish_action(action, result.as_ref());
            }
            lsp::Event::Diagnostic(rev, issue) if rev == self.buffer.revision => {
                let diagnostic = issue.map(|(line, col, message)| {
                    // Keep the cause visible on one line even below a long module root.
                    if let Some((at, detail)) = crate::runtime::module_error(&message) {
                        let path = std::path::Path::new(&at.source);
                        let file = path
                            .file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy();
                        return format!(
                            "LSP {line}:{} Runtime Error at {file}:{}:{}: {detail}",
                            col + 1,
                            at.line,
                            at.column + 1
                        );
                    }
                    self.tool_message(format!("LSP {line}:{} {message}", col + 1))
                });
                if diagnostic == self.services.diagnostic {
                    return redraw;
                }
                self.services.diagnostic = diagnostic;
            }
            lsp::Event::RetryCompletion(rev, cursor)
                if rev == self.buffer.revision && self.can_complete_at(cursor) =>
            {
                if let Some(request) = self.services.completing.take() {
                    self.complete_local(request.indent);
                }
            }
            lsp::Event::Completion(rev, cursor, choices)
                if rev == self.buffer.revision && self.can_complete_at(cursor) =>
            {
                let Some(request) = self.services.completing.take() else {
                    return redraw;
                };
                match (choices, request.propertee) {
                    (Some(mut c), Some((range, module))) => {
                        c.range = range;
                        if module {
                            c.choices.retain(|word| !word.starts_with('_'));
                        }
                        self.show_completion(c);
                    }
                    (Some(c), None) => self.completion = Some(c),
                    (None, _) => self.message = "No completions".into(),
                }
            }
            lsp::Event::Colors(rev, spans) if rev == self.buffer.revision => {
                if let Some(Highlighting::ProperTee(syntax)) = &mut self.syntax {
                    lsp::semantic::apply(syntax, &spans);
                }
            }
            lsp::Event::Signature(rev, cursor, reply)
                if rev == self.buffer.revision
                    && self.services.call.is_some()
                    && self.buffer.cursor() == cursor
                    && self.buffer.selection().is_none()
                    && !self.mode.vi_command()
                    && matches!(self.panel, Panel::Editing) =>
            {
                self.services.signature_received = true;
                self.signature = match reply {
                    lsp::SignatureReply::Resolved(hint) => hint,
                    lsp::SignatureReply::UseLocal => self.propertee().and_then(|syntax| {
                        syntax.signature(
                            self.buffer.text(),
                            cursor,
                            self.services.path.as_deref(),
                            None,
                        )
                    }),
                };
            }
            lsp::Event::Offline(message) => {
                let action = self.services.lsp.as_mut().and_then(lsp::Lsp::cancel_action);
                self.services.lsp = None;
                if self.services.call.is_some() && !self.services.signature_received {
                    self.update_signature(false);
                }
                self.services.call = None;
                self.services.diagnostic = message.map(|m| format!("LSP: {m}"));
                if self.services.propertee {
                    if let Some(syntax) = &mut self.syntax {
                        syntax.refresh(self.buffer.text(), None);
                    }
                }
                if let Some(request) = self.services.completing.take() {
                    if self.can_complete_at(request.cursor) {
                        self.complete_local(request.indent);
                    }
                }
                if let Some(action) = action {
                    self.finish_action(action, None);
                }
            }
            _ => return redraw,
        }
        // Single-candidate Tab can edit the buffer outside the key handler.
        if self.buffer.revision != revision {
            self.refresh_language();
            self.update_signature(true);
        }
        true
    }
}
