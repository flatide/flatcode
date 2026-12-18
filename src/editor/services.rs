//! Optional external editor tools. Only the matching buffer revision can
//! receive a completion, diagnostic or formatting edit.
use super::{Buffer, Document, Editor, Highlighting, Language, Panel, ScriptFile};
use crate::language::lsp::{actions, Action};
use crate::language::{apply_format, lsp};
use crate::runtime::formatter;
use std::ops::Range;

struct CompletionRequest {
    cursor: usize,
    indent: bool,
    // The local lexer knows which identifier to replace and whether the
    // user is completing a module member (hide private names only there).
    propertee: Option<(Range<usize>, bool)>,
}

#[derive(Default)]
pub struct Services {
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

    pub(super) fn new(file: &ScriptFile, buffer: &Buffer) -> Self {
        let mut tools = Self::default();
        if let Some(path) = file.path.as_deref() {
            if Language::of(Some(path)) == Language::ProperTee {
                // The editor selects the runtime after restoring its documents.
                tools.propertee = true;
                tools.connect_on_poll = true;
                return tools;
            }
            match lsp::Lsp::start(path, buffer.text(), buffer.revision) {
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
        file: &ScriptFile,
        buffer: &Buffer,
    ) {
        if !std::mem::take(&mut self.connect_on_poll) {
            return;
        }
        if let Some(path) = file.path.as_deref() {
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

    pub(super) fn saved(&mut self) {
        if let Some(client) = &mut self.lsp {
            client.saved();
        } else if self.connect_on_poll {
            self.saved_before_open = true;
        }
    }

    pub(super) fn request_signature(&mut self, context: Option<(usize, usize)>, cursor: usize) {
        if !self.signature_received || self.call != context {
            self.signature_received = false;
            self.call = context;
            if let Some(client) = &mut self.lsp {
                client.signature_at(context.map(|(open, argument)| (cursor, open, argument)));
            }
        }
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
            doc.finish_hover(at, None);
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
    fn finish_hover(&mut self, at: usize, text: Option<String>) {
        let text = text.or_else(|| {
            let korean = ["LC_ALL", "LC_MESSAGES", "LANG"]
                .into_iter()
                .find_map(|key| std::env::var(key).ok().filter(|s| !s.is_empty()))
                .is_some_and(|s| s.to_ascii_lowercase().starts_with("ko"));
            self.propertee()?
                .local_hover(self.buffer.text(), at, self.file.path.as_deref(), korean)
        });
        self.services.hover = text.map(|s| (at, s));
    }

    fn finish_action(&mut self, action: Action, result: Option<&propertee_core::value::Value>) {
        match action {
            Action::Definition(at) => {
                self.services.definition = Some((at, actions::definition(result)))
            }
            Action::Hover(at) => self.finish_hover(at, actions::hover(result)),
            Action::Format => {
                if matches!(result, None | Some(propertee_core::value::Value::Null)) {
                    self.format_local();
                } else if let Some(formatted) = actions::format(self.buffer.text(), result) {
                    let applied =
                        crate::language::apply_propertee_format(&mut self.buffer, &formatted);
                    self.report_format(applied);
                } else {
                    self.message = "Format stopped: invalid language server edits".into();
                }
            }
        }
    }

    pub(super) fn refresh_language(&mut self) {
        self.services.cancel_action();
        // An extensionless file can gain or lose a Bash shebang during editing.
        if self.syntax.is_none() != (self.language() == Language::Plain) {
            self.syntax = Highlighting::for_file(&self.file, self.buffer.text());
            self.services = Services::new(&self.file, &self.buffer);
            self.completion = None;
        } else if let Some(syntax) = &mut self.syntax {
            syntax.refresh(self.buffer.text());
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
        let Some(path) = self.file.path.as_deref() else {
            return;
        };
        self.services.cancel_format();
        match formatter::Format::start(path, self.buffer.text(), self.buffer.revision) {
            Ok(job) => {
                self.services.formatter = Some(job);
                self.message = "Formatting…".into();
            }
            Err(e) => self.message = e.to_string(),
        }
    }

    fn poll_formatter(&mut self) -> bool {
        let Some(job) = &mut self.services.formatter else {
            return false;
        };
        if self.buffer.revision != job.revision || self.file.path.as_ref() != Some(&job.path) {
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
            Err(e) => self.message = e.to_string(),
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
                self.services.diagnostic =
                    issue.map(|(line, col, message)| format!("LSP {line}:{} {message}", col + 1));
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
            lsp::Event::Signature(rev, cursor, hint)
                if rev == self.buffer.revision
                    && self.services.call.is_some()
                    && self.buffer.cursor() == cursor
                    && self.buffer.selection().is_none()
                    && !self.mode.vi_command()
                    && matches!(self.panel, Panel::Editing) =>
            {
                self.services.signature_received = true;
                if hint.is_some() {
                    self.signature = hint;
                }
            }
            lsp::Event::Offline(message) => {
                let action = self.services.lsp.as_mut().and_then(lsp::Lsp::cancel_action);
                self.services.lsp = None;
                self.services.call = None;
                self.services.diagnostic = message.map(|m| format!("LSP: {m}"));
                if self.services.propertee {
                    if let Some(syntax) = &mut self.syntax {
                        syntax.refresh(self.buffer.text());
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
