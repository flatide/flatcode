//! Optional external editor tools. Only the matching buffer revision can
//! receive a completion, diagnostic or formatting edit.
use super::{Buffer, Document, Highlighting, Language, Panel, ScriptFile};
use crate::language::{apply_format, lsp};
use crate::runtime::formatter;

#[derive(Default)]
pub struct Services {
    lsp: Option<lsp::Lsp>,
    completing: bool,
    pub diagnostic: Option<String>,
    formatter: Option<formatter::Format>,
}

impl Services {
    pub(super) fn new(file: &ScriptFile, buffer: &Buffer) -> Self {
        let mut tools = Self::default();
        if let Some(path) = file.path.as_deref() {
            match lsp::Lsp::start(path, buffer.text(), buffer.revision) {
                Ok(client) => tools.lsp = client,
                Err(e) => tools.diagnostic = Some(format!("LSP: {e}")),
            }
        }
        tools
    }

    pub(super) fn pending(&self) -> bool {
        self.formatter.is_some() || self.lsp.as_ref().is_some_and(lsp::Lsp::is_pending)
    }

    pub(super) fn complete(&mut self, buffer: &Buffer) -> bool {
        self.completing = self
            .lsp
            .as_mut()
            .is_some_and(|client| client.complete(buffer.text(), buffer.cursor(), buffer.revision));
        self.completing
    }

    pub(super) fn cancel_completion(&mut self) {
        self.completing = false;
    }

    pub(super) fn cancel_format(&mut self) {
        self.formatter = None;
    }
}

impl Document {
    pub(super) fn refresh_language(&mut self) {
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

    pub(super) fn poll_services(&mut self) -> bool {
        let redraw = self.poll_formatter();
        let Some(event) = self.services.lsp.as_mut().and_then(lsp::Lsp::poll) else {
            return redraw;
        };
        match event {
            lsp::Event::Diagnostic(rev, issue) if rev == self.buffer.revision => {
                self.services.diagnostic =
                    issue.map(|(line, col, message)| format!("LSP {line}:{} {message}", col + 1));
            }
            lsp::Event::Completion(rev, cursor, choices)
                if self.services.completing
                    && rev == self.buffer.revision
                    && cursor == self.buffer.cursor()
                    && self.buffer.selection().is_none()
                    && matches!(self.panel, Panel::Editing) =>
            {
                self.services.completing = false;
                self.completion = choices;
                if self.completion.is_none() {
                    self.message = "No completions".into();
                }
            }
            lsp::Event::Error(message) => {
                self.services.lsp = None;
                self.services.diagnostic = Some(format!("LSP: {message}"));
            }
            _ => return redraw,
        }
        true
    }
}
