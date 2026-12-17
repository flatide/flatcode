//! Optional language servers. Each document owns its stdio connection.
//! LSP uses the same byte-counted JSON frames as DAP, with a JSON-RPC body.
use super::{Completion, Language};
use propertee_cli::dap_wire::{as_list, as_map, encode_frame, int_or_zero, obj, FrameReader};
use propertee_core::value::{Obj, Value};
use rustix::process::{kill_process_group, Pid, Signal};
use std::io::{self, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

type Diagnostic = (u32, u32, String);

pub enum Event {
    Diagnostic(u64, Option<Diagnostic>),
    Completion(u64, usize, Option<Completion>),
    Error(String),
}

pub struct Lsp {
    language_id: &'static str,
    child: Child,
    outgoing: SyncSender<Obj>,
    incoming: Receiver<Obj>,
    uri: String,
    source: String,
    revision: u64,
    ready: bool,
    changed: Option<Instant>,
    deadline: Instant,
    sequence: i32,
    cursor: Option<usize>,
    requested: Option<Instant>,
}

fn uri(path: &Path) -> String {
    use std::fmt::Write;
    let mut s = String::from("file://");
    for &b in path.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            s.push(char::from(b));
        } else {
            write!(&mut s, "%{b:02X}").unwrap();
        }
    }
    s
}

impl Lsp {
    pub fn start(path: &Path, source: &str, revision: u64) -> io::Result<Option<Self>> {
        let (key, language_id) = match Language::detect(Some(path), source) {
            Language::Python => ("FLATCODE_PYTHON_LSP", "python"),
            Language::Bash => ("FLATCODE_BASH_LSP", "shellscript"),
            _ => return Ok(None),
        };
        let config = std::env::var(key).unwrap_or_default();
        let args = shlex::split(&config)
            .ok_or_else(|| io::Error::other(format!("Invalid quoting in {key}")))?;
        let Some((program, args)) = args.split_first() else {
            return Ok(None);
        };
        let path = crate::file::path_key(path);
        let mut child = Command::new(program)
            .args(args)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut writer = child.stdin.take().unwrap();
        let mut reader = FrameReader::new(BufReader::new(child.stdout.take().unwrap()));
        let (outgoing, messages) = mpsc::sync_channel(8);
        let (frames, incoming) = mpsc::sync_channel(32);
        // A busy server must never block an edit or accumulate unlimited snapshots.
        thread::spawn(move || {
            for message in messages {
                if writer.write_all(&encode_frame(&message)).is_err() {
                    break;
                }
            }
        });
        thread::spawn(move || {
            while let Ok(Some(frame)) = reader.read_message() {
                if frames.send(frame).is_err() {
                    break;
                }
            }
        });
        let client = Self {
            language_id,
            child,
            outgoing,
            incoming,
            uri: uri(&path),
            source: source.into(),
            revision,
            ready: false,
            changed: None,
            deadline: Instant::now() + Duration::from_secs(10),
            sequence: 1,
            cursor: None,
            requested: None,
        };
        let diagnostics = obj([("versionSupport", true.into())]);
        let document = obj([
            ("publishDiagnostics", diagnostics.into()),
            ("completion", Obj::new().into()),
        ]);
        client.send(
            "initialize",
            obj([
                ("processId", Value::Int(std::process::id().into())),
                ("rootUri", uri(path.parent().unwrap_or(&path)).into()),
                (
                    "capabilities",
                    obj([("textDocument", document.into())]).into(),
                ),
            ]),
            Some(1),
        )?;
        Ok(Some(client))
    }

    fn send(&self, method: &str, params: Obj, id: Option<i32>) -> io::Result<()> {
        let mut frame = obj([
            ("jsonrpc", "2.0".into()),
            ("method", method.into()),
            ("params", params.into()),
        ]);
        if let Some(id) = id {
            frame.insert("id", id.into());
        }
        self.queue(frame)
    }

    fn queue(&self, frame: Obj) -> io::Result<()> {
        self.outgoing
            .try_send(frame)
            .map_err(|_| io::Error::other("Language server unavailable"))
    }

    pub fn change(&mut self, source: &str, revision: u64) {
        if revision != self.revision {
            source.clone_into(&mut self.source);
            self.revision = revision;
            self.changed = Some(Instant::now());
            self.cursor = None;
        }
    }

    pub fn complete(&mut self, source: &str, cursor: usize, revision: u64) -> bool {
        if !source[..cursor].ends_with(|c| c == '.' || identifier(c)) {
            return false;
        }
        self.change(source, revision);
        self.cursor = Some(cursor);
        self.requested = None;
        true
    }

    pub fn is_pending(&self) -> bool {
        !self.ready
            || self.changed.is_some()
            || self.cursor.is_some()
            || Instant::now() < self.deadline
    }

    pub fn poll(&mut self) -> Option<Event> {
        self.tick()
            .unwrap_or_else(|e| Some(Event::Error(e.to_string())))
    }

    fn tick(&mut self) -> io::Result<Option<Event>> {
        // Drain old replies before publishing a newer revision. Some servers
        // don't attach a version number to publishDiagnostics notifications.
        for _ in 0..32 {
            match self.incoming.try_recv() {
                Ok(frame) => {
                    if let Some(event) = self.receive(frame)? {
                        return Ok(Some(event));
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(_) => return Err(io::Error::other("Language server disconnected")),
            }
        }
        let now = Instant::now();
        if !self.ready {
            if now > self.deadline {
                return Err(io::Error::other("Language server startup timed out"));
            }
            return Ok(None);
        }
        if let Some(time) = self.changed {
            if self.cursor.is_none() && time.elapsed() < Duration::from_millis(120) {
                return Ok(None);
            }
            let text = obj([("text", self.source.as_str().into())]);
            self.send(
                "textDocument/didChange",
                obj([
                    ("textDocument", self.document().into()),
                    ("contentChanges", vec![text.into()].into()),
                ]),
                None,
            )?;
            self.changed = None;
            self.deadline = now + Duration::from_secs(3);
        }
        if let Some(cursor) = self.cursor {
            if let Some(requested) = self.requested {
                if requested.elapsed() >= Duration::from_secs(5) {
                    self.cursor = None;
                    return Ok(Some(Event::Completion(self.revision, cursor, None)));
                }
            } else {
                self.sequence += 1;
                self.send(
                    "textDocument/completion",
                    obj([
                        (
                            "textDocument",
                            obj([("uri", self.uri.as_str().into())]).into(),
                        ),
                        ("position", position(&self.source[..cursor]).into()),
                    ]),
                    Some(self.sequence),
                )?;
                self.requested = Some(now);
            }
        }
        Ok(None)
    }

    fn document(&self) -> Obj {
        obj([
            ("uri", self.uri.as_str().into()),
            ("version", Value::Int(self.revision as i64)),
        ])
    }

    fn receive(&mut self, frame: Obj) -> io::Result<Option<Event>> {
        let method = frame.get("method").and_then(Value::as_str);
        if let (Some(method), Some(id)) = (method, frame.get("id")) {
            let mut reply = obj([("jsonrpc", "2.0".into()), ("id", id.clone())]);
            if method == "workspace/configuration" {
                let n = as_list(as_map(frame.get("params")).get("items")).len();
                reply.insert("result", vec![Value::Null; n].into());
            } else {
                reply.insert(
                    "error",
                    obj([
                        ("code", (-32601).into()),
                        ("message", "Method not found".into()),
                    ])
                    .into(),
                );
            }
            self.queue(reply)?;
        } else if method == Some("textDocument/publishDiagnostics") && self.changed.is_none() {
            let params = as_map(frame.get("params"));
            if params.get("uri").and_then(Value::as_str) == Some(&self.uri)
                && !matches!(params.get("version"), Some(Value::Int(v)) if *v != self.revision as i64)
            {
                self.deadline = Instant::now();
                let diagnostic = first_diagnostic(&self.source, &params);
                return Ok(Some(Event::Diagnostic(self.revision, diagnostic)));
            }
        } else if method.is_none() && int_or_zero(frame.get("id")) == self.sequence {
            if !self.ready {
                if let Some(error) = frame.get("error") {
                    let detail = as_map(Some(error));
                    let message = detail
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Language server initialization failed");
                    return Err(io::Error::other(message));
                }
                self.send("initialized", Obj::new(), None)?;
                let mut doc = self.document();
                doc.insert("languageId", self.language_id.into());
                doc.insert("text", self.source.as_str().into());
                self.send(
                    "textDocument/didOpen",
                    obj([("textDocument", doc.into())]),
                    None,
                )?;
                self.ready = true;
                self.changed = None;
                self.deadline = Instant::now() + Duration::from_secs(5);
            } else if self.requested.is_some() {
                if let Some(cursor) = self.cursor.take() {
                    // A rejected or cancelled completion leaves diagnostics running.
                    let choices = completions(&self.source, cursor, frame.get("result"));
                    return Ok(Some(Event::Completion(self.revision, cursor, choices)));
                }
            }
        }
        Ok(None)
    }
}

impl Drop for Lsp {
    fn drop(&mut self) {
        let _ = kill_process_group(Pid::from_child(&self.child), Signal::KILL);
        let _ = self.child.wait();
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
