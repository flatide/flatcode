//! Stdio language servers. Each document tracks requests against one revision.
//! ProperTee uses one server per editor, with a URI for each open .tee file.
pub(crate) mod actions;
pub(crate) mod semantic;
mod server;

use super::{Completion, Language, Signature};
use crate::process::configured;
use propertee_cli::dap_wire::{as_list, as_map, int_or_zero, obj};
use propertee_core::value::{Obj, Value};
use server::{Server, Shared};
use std::io;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

type Diagnostic = (u32, u32, String);

#[derive(Clone, Copy)]
pub enum Action {
    Definition(usize),
    Hover(usize),
    Format,
}

pub enum SignatureReply {
    Resolved(Option<Signature>),
    UseLocal,
}

pub enum Event {
    Diagnostic(u64, Option<Diagnostic>),
    Completion(u64, usize, Option<Completion>),
    RetryCompletion(u64, usize),
    Signature(u64, usize, SignatureReply),
    Colors(u64, Vec<semantic::Span>),
    Action(u64, Action, Option<Value>),
    Offline(Option<String>),
}

#[derive(Default)]
pub struct ProperTee {
    server: Option<Shared>,
}

impl ProperTee {
    pub fn open(
        &mut self,
        runtime: Option<&Path>,
        path: &Path,
        source: &str,
        revision: u64,
    ) -> io::Result<Option<Lsp>> {
        let path = crate::file::path_key(path);
        if self.server.is_none() {
            let key = "FLATCODE_PROPERTEE_LSP";
            let (command, probe) = if std::env::var_os(key).is_some() {
                let Some(command) = configured(key)? else {
                    return Ok(None);
                };
                (command, false)
            } else if let Some(runtime) = runtime {
                let mut command = Command::new(runtime);
                command.arg("--lsp");
                (command, true)
            } else {
                return Ok(None);
            };
            self.server = Some(Server::start(
                command,
                uri(path.parent().unwrap_or(&path)),
                true,
                probe,
            ));
        }
        let server = self.server.as_ref().unwrap();
        if server.borrow().closed {
            return Ok(None);
        }
        Ok(Some(Lsp::new(
            server.clone(),
            "propertee",
            &path,
            source,
            revision,
        )))
    }
}

struct Pending {
    id: i32,
    sent: Instant,
}

impl Pending {
    fn cancel(slot: &mut Option<Self>, server: &Shared) {
        if let Some(request) = slot.take() {
            server.borrow_mut().forget(request.id);
        }
    }

    fn expired(&self) -> bool {
        self.sent.elapsed() >= Duration::from_secs(5)
    }
}

pub struct Lsp {
    language_id: &'static str,
    server: Shared,
    uri: String,
    source: String,
    revision: u64,
    opened: bool,
    changed: Option<Instant>,
    saved: bool,
    cursor: Option<usize>,
    completion: Option<Pending>,
    tokens: Option<Pending>,
    call: Option<(usize, usize, usize)>, // cursor, opening parenthesis, argument
    signature: Option<Pending>,
    action: Option<Action>,
    action_request: Option<Pending>,
}

fn uri(path: &Path) -> String {
    use std::fmt::Write;
    let mut s = String::from("file://");
    #[cfg(windows)]
    let name = path.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    let name = name.strip_prefix("//?/").unwrap_or(&name);
    #[cfg(windows)]
    let bytes = if let Some(unc) = name
        .strip_prefix("//")
        .or_else(|| name.strip_prefix("UNC/"))
    {
        unc.as_bytes()
    } else if let [drive, b':', b'/', ..] = name.as_bytes() {
        write!(&mut s, "/{}:", char::from(drive.to_ascii_uppercase())).unwrap();
        &name.as_bytes()[2..]
    } else {
        name.as_bytes()
    };
    #[cfg(unix)]
    let bytes = path.as_os_str().as_encoded_bytes();
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            s.push(char::from(b));
        } else {
            write!(&mut s, "%{b:02X}").unwrap();
        }
    }
    s
}

impl Lsp {
    pub fn start(
        language: Language,
        path: &Path,
        source: &str,
        revision: u64,
    ) -> io::Result<Option<Self>> {
        let (key, language_id) = match language {
            Language::Python => ("FLATCODE_PYTHON_LSP", "python"),
            Language::Bash => ("FLATCODE_BASH_LSP", "shellscript"),
            _ => return Ok(None),
        };
        let Some(command) = configured(key)? else {
            return Ok(None);
        };
        let path = crate::file::path_key(path);
        let server = Server::start(command, uri(path.parent().unwrap_or(&path)), false, false);
        Ok(Some(Self::new(
            server,
            language_id,
            &path,
            source,
            revision,
        )))
    }

    fn new(
        server: Shared,
        language_id: &'static str,
        path: &Path,
        source: &str,
        revision: u64,
    ) -> Self {
        let uri = uri(path);
        server.borrow_mut().register(&uri, revision);
        Self {
            server,
            language_id,
            uri,
            source: source.into(),
            revision,
            opened: false,
            changed: None,
            saved: false,
            cursor: None,
            completion: None,
            tokens: None,
            call: None,
            signature: None,
            action: None,
            action_request: None,
        }
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn change(&mut self, source: &str, revision: u64) {
        if revision != self.revision {
            source.clone_into(&mut self.source);
            self.revision = revision;
            self.changed = Some(Instant::now());
            self.server.borrow_mut().edited(&self.uri);
            self.cancel_completion();
            self.cancel_action();
            self.signature_at(None);
            Pending::cancel(&mut self.tokens, &self.server);
        }
    }

    pub fn saved(&mut self) {
        if self.language_id == "propertee" {
            self.saved = true;
        }
    }

    pub fn cancel_completion(&mut self) {
        Pending::cancel(&mut self.completion, &self.server);
        self.cursor = None;
    }

    pub fn complete(&mut self, source: &str, cursor: usize, revision: u64) -> bool {
        let before = &source[..cursor];
        let separator = if self.language_id == "propertee" {
            "::"
        } else {
            "."
        };
        if !before.ends_with(identifier) && !before.ends_with(separator) {
            return false;
        }
        self.change(source, revision);
        self.cancel_completion();
        self.cursor = Some(cursor);
        true
    }

    pub fn signature_at(&mut self, context: Option<(usize, usize, usize)>) {
        if self.call != context {
            Pending::cancel(&mut self.signature, &self.server);
            self.call = context;
        }
    }

    pub fn action(&mut self, action: Action) -> bool {
        // Passive mouse movement must not replace an explicit command.
        if matches!(action, Action::Hover(_))
            && matches!(self.action, Some(Action::Definition(_) | Action::Format))
        {
            return false;
        }
        self.cancel_action();
        let server = self.server.borrow();
        if server.closed || (server.ready && !server.supports(action)) {
            return false;
        }
        self.action = Some(action);
        true
    }

    pub fn action_summary(&self) -> String {
        let server = self.server.borrow();
        if !server.ready {
            return "ProperTee LSP connecting".into();
        }
        let actions = [
            (Action::Hover(0), "Hover"),
            (Action::Definition(0), "Definition"),
            (Action::Format, "Format"),
        ];
        let names: Vec<_> = actions
            .into_iter()
            .filter_map(|(action, name)| server.supports(action).then_some(name))
            .collect();
        if names.is_empty() {
            "ProperTee LSP basic | Built-in Hover, Definition, Format".into()
        } else {
            format!("ProperTee LSP | {}", names.join(", "))
        }
    }

    pub fn cancel_action(&mut self) -> Option<Action> {
        Pending::cancel(&mut self.action_request, &self.server);
        self.action.take()
    }

    pub fn cancel_hover(&mut self) -> bool {
        matches!(self.action, Some(Action::Hover(_))) && self.cancel_action().is_some()
    }

    pub fn cancel_definition(&mut self) {
        if matches!(self.action, Some(Action::Definition(_))) {
            self.cancel_action();
        }
    }

    pub fn is_pending(&self) -> bool {
        !self.opened
            || self.action.is_some()
            || self.changed.is_some()
            || self.saved
            || self.cursor.is_some()
            || self.call.is_some()
            || self.tokens.is_some()
            || self.server.borrow().pending(&self.uri)
    }

    pub fn poll(&mut self) -> Option<Event> {
        self.tick().unwrap_or_else(|e| {
            self.server.borrow_mut().close();
            Some(Event::Offline(Some(e.to_string())))
        })
    }

    fn document(&self) -> Obj {
        obj([
            ("uri", self.uri.as_str().into()),
            ("version", Value::Int(self.revision as i64)),
        ])
    }

    fn identifier(&self) -> Obj {
        obj([("uri", self.uri.as_str().into())])
    }

    fn request(&self, method: &str, cursor: Option<usize>) -> io::Result<Pending> {
        let mut params = obj([("textDocument", self.identifier().into())]);
        if let Some(cursor) = cursor {
            params.insert("position", position(&self.source[..cursor]).into());
        } else if method == "textDocument/formatting" {
            let options = obj([
                ("tabSize", Value::Int(crate::buffer::TAB_STOP as i64)),
                ("insertSpaces", true.into()),
            ]);
            params.insert("options", options.into());
        }
        let id = self
            .server
            .borrow_mut()
            .request(&self.uri, method, params)?;
        Ok(Pending {
            id,
            sent: Instant::now(),
        })
    }

    fn tick(&mut self) -> io::Result<Option<Event>> {
        if self.server.borrow().closed {
            return Ok(Some(Event::Offline(None)));
        }
        // Drain old replies before publishing a newer revision. Some servers
        // don't attach a version number to diagnostic notifications.
        for _ in 0..32 {
            let frame = self.server.borrow_mut().next(&self.uri)?;
            let Some(frame) = frame else { break };
            if let Some(event) = self.receive(frame) {
                return Ok(Some(event));
            }
        }
        if self.server.borrow().closed {
            return Ok(Some(Event::Offline(None)));
        }
        if !self.server.borrow().ready || (!self.opened && !self.server.borrow().can_open()) {
            return Ok(None);
        }
        if !self.opened || self.changed.is_some() {
            if !self.opened {
                let mut doc = self.document();
                doc.insert("languageId", self.language_id.into());
                doc.insert("text", self.source.as_str().into());
                self.server
                    .borrow()
                    .notify("textDocument/didOpen", obj([("textDocument", doc.into())]))?;
                self.opened = true;
            } else {
                let trigger = self
                    .call
                    .is_some_and(|(cursor, _, _)| self.source[..cursor].ends_with(['(', ')', ',']));
                if self.cursor.is_none()
                    && self.action.is_none()
                    && !self.saved
                    && !trigger
                    && !self.server.borrow().flush_requested(&self.uri)
                    && self
                        .changed
                        .is_some_and(|t| t.elapsed() < Duration::from_millis(120))
                {
                    return Ok(None);
                }
                let text = obj([("text", self.source.as_str().into())]);
                self.server.borrow().notify(
                    "textDocument/didChange",
                    obj([
                        ("textDocument", self.document().into()),
                        ("contentChanges", vec![text.into()].into()),
                    ]),
                )?;
            }
            self.changed = None;
            self.server.borrow_mut().synced(&self.uri, self.revision);
            if self.server.borrow().legend.is_some() {
                self.tokens = Some(self.request("textDocument/semanticTokens/full", None)?);
            }
        }
        if self.saved {
            self.server.borrow_mut().saved(&self.uri)?;
            self.saved = false;
        }
        if self.tokens.as_ref().is_some_and(Pending::expired) {
            Pending::cancel(&mut self.tokens, &self.server);
        }
        let lookup = matches!(self.action, Some(Action::Definition(_) | Action::Hover(_)))
            && self.action_request.is_none()
            || self.cursor.is_some() && self.completion.is_none()
            || self.call.is_some() && self.signature.is_none();
        if lookup && self.language_id == "propertee" && !self.server.borrow_mut().modules_current()
        {
            return Ok(None);
        }
        if let Some(action) = self.action {
            if !self.server.borrow().supports(action)
                || self.action_request.as_ref().is_some_and(Pending::expired)
            {
                self.cancel_action();
                return Ok(Some(Event::Action(self.revision, action, None)));
            }
            if self.action_request.is_none() {
                let (method, cursor) = match action {
                    Action::Definition(at) => ("textDocument/definition", Some(at)),
                    Action::Hover(at) => ("textDocument/hover", Some(at)),
                    Action::Format => ("textDocument/formatting", None),
                };
                self.action_request = Some(self.request(method, cursor)?);
            }
        }
        if let Some(cursor) = self.cursor {
            if !self.server.borrow().completion
                || self.completion.as_ref().is_some_and(Pending::expired)
            {
                self.cancel_completion();
                return Ok(Some(Event::RetryCompletion(self.revision, cursor)));
            }
            if self.completion.is_none() {
                self.completion = Some(self.request("textDocument/completion", Some(cursor))?);
            }
        }
        if let Some((cursor, _, _)) = self.call {
            if !self.server.borrow().signature_help
                || self.signature.as_ref().is_some_and(Pending::expired)
            {
                self.signature_at(None);
                return Ok(Some(Event::Signature(
                    self.revision,
                    cursor,
                    SignatureReply::UseLocal,
                )));
            } else if self.signature.is_none() {
                self.signature = Some(self.request("textDocument/signatureHelp", Some(cursor))?);
            }
        }
        Ok(None)
    }

    fn receive(&mut self, frame: Obj) -> Option<Event> {
        if frame.get("method").is_some() {
            let params = as_map(frame.get("params"));
            if self.changed.is_none() {
                return Some(Event::Diagnostic(
                    self.revision,
                    first_diagnostic(&self.source, &params),
                ));
            }
            return None;
        }
        let id = int_or_zero(frame.get("id"));
        let result = frame.get("result");
        if self.action_request.as_ref().is_some_and(|r| r.id == id) {
            self.action_request = None;
            return Some(Event::Action(
                self.revision,
                self.action.take()?,
                result.cloned(),
            ));
        }
        if self.completion.as_ref().is_some_and(|r| r.id == id) {
            self.completion = None;
            let cursor = self.cursor.take()?;
            if frame.get("error").is_some() {
                return Some(Event::RetryCompletion(self.revision, cursor));
            }
            let choices = completions(&self.source, cursor, result);
            return Some(Event::Completion(self.revision, cursor, choices));
        }
        if self.signature.as_ref().is_some_and(|r| r.id == id) {
            self.signature = None;
            let (cursor, open, argument) = self.call.take()?;
            let hint = Signature::from_lsp(&as_map(result), &self.source, open, argument);
            let reply = if hint.is_some() || matches!(result, Some(Value::Null)) {
                SignatureReply::Resolved(hint)
            } else {
                SignatureReply::UseLocal
            };
            return Some(Event::Signature(self.revision, cursor, reply));
        }
        if self.tokens.as_ref().is_some_and(|r| r.id == id) {
            self.tokens = None;
            if matches!(result, Some(Value::Null)) {
                return Some(Event::Colors(self.revision, Vec::new()));
            }
            let server = self.server.borrow();
            let spans = server
                .legend
                .as_ref()?
                .decode(&self.source, &as_map(result))?;
            return Some(Event::Colors(self.revision, spans));
        }
        None
    }
}

impl Drop for Lsp {
    fn drop(&mut self) {
        let mut server = self.server.borrow_mut();
        if self.opened && !server.closed {
            if self.saved {
                let _ = server.saved(&self.uri);
            }
            let _ = server.notify(
                "textDocument/didClose",
                obj([("textDocument", self.identifier().into())]),
            );
        }
        server.unregister(&self.uri);
    }
}

fn line_starts(text: &str) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(0).chain(
        text.match_indices(['\r', '\n'])
            .filter(|&(i, c)| c != "\r" || !text[i + 1..].starts_with('\n'))
            .map(|(i, _)| i + 1),
    )
}

fn position(before: &str) -> Obj {
    let (line, start) = line_starts(before).enumerate().last().unwrap();
    obj([
        ("line", Value::Int(line as i64)),
        (
            "character",
            Value::Int(before[start..].encode_utf16().count() as i64),
        ),
    ])
}

fn first_diagnostic(source: &str, params: &Obj) -> Option<Diagnostic> {
    let (_, row, units, message) = as_list(params.get("diagnostics"))
        .iter()
        .filter_map(|item| {
            let d = as_map(Some(item));
            let loc = as_map(as_map(d.get("range")).get("start"));
            let message: String = d
                .get("message")?
                .as_str()?
                .lines()
                .next()?
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            Some((
                int_or_zero(d.get("severity")).max(1),
                int_or_zero(loc.get("line")).max(0) as usize,
                int_or_zero(loc.get("character")),
                message,
            ))
        })
        .min()?;
    let start = line_starts(source).nth(row)?;
    let mut offset = 0;
    let column = source[start..]
        .chars()
        .take_while(|&c| {
            offset += c.len_utf16() as i32;
            c != '\r' && c != '\n' && offset <= units
        })
        .count();
    Some((row as u32 + 1, column as u32, message))
}

fn identifier(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

fn completions(source: &str, cursor: usize, result: Option<&Value>) -> Option<Completion> {
    let items = match result {
        Some(Value::Array(_)) => as_list(result),
        _ => as_list(as_map(result).get("items")),
    };
    let start = source[..cursor].trim_end_matches(identifier).len();
    let end = source.len() - source[cursor..].trim_start_matches(identifier).len();
    let prefix = &source[start..cursor];
    let mut choices = Vec::new();
    for item in items {
        let entry = as_map(Some(&item));
        let edit = as_map(entry.get("textEdit"));
        // Flatcode's completion menu replaces one word. Never apply snippets,
        // extra file edits or commands supplied by a server.
        let word = [
            edit.get("newText"),
            entry.get("insertText"),
            entry.get("label"),
        ]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|s| !s.is_empty() && s.starts_with(prefix) && s.chars().all(identifier));
        if let Some(word) = word {
            choices.push(word.to_owned());
        }
    }
    choices.sort_unstable();
    choices.dedup();
    (!choices.is_empty()).then_some(Completion {
        range: start..end,
        choices,
        selected: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsp_paths_and_positions_preserve_utf8_and_crlf() {
        assert_eq!(uri(Path::new("/예 #.py")), "file:///%EC%98%88%20%23.py");
        let source = "a\r\nb\r😀한";
        let pos = position(source);
        assert_eq!(int_or_zero(pos.get("line")), 2);
        assert_eq!(int_or_zero(pos.get("character")), 3);
        let issue = obj([
            ("message", "name missing\nmore".into()),
            ("range", obj([("start", pos.into())]).into()),
        ]);
        let params = obj([("diagnostics", vec![issue.into()].into())]);
        assert_eq!(
            first_diagnostic(source, &params),
            Some((3, 2, "name missing".into()))
        );
    }

    #[test]
    fn lsp_completion_filters_snippets_and_replaces_one_identifier() {
        let items = vec![
            obj([
                ("label", "print".into()),
                ("insertText", "print($0)".into()),
            ])
            .into(),
            obj([("label", "len".into())]).into(),
            obj([("label", "print".into())]).into(),
        ];
        let source = "한글.prix";
        let list = obj([("items", items.into())]);
        let completion = completions(source, source.len() - 1, Some(&list.into())).unwrap();
        assert_eq!(&source[completion.range], "prix");
        assert_eq!(completion.choices, ["print"]);
    }
}
