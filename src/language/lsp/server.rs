//! One stdio JSON-RPC connection. ProperTee shares it across all open .tee
//! documents. Requests are routed by id, diagnostics by document URI.
use super::{semantic, Action, Obj, Value};
use propertee_cli::dap_wire::{as_list, as_map, encode_frame, int_or_zero, obj, FrameReader};
use rustix::process::{kill_process_group, Pid, Signal};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

pub(super) type Shared = Rc<RefCell<Server>>;

struct Transport {
    child: Child,
    outgoing: SyncSender<Obj>,
    incoming: Receiver<Obj>,
}

impl Transport {
    fn new(mut command: Command) -> io::Result<Self> {
        let mut child = command
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut writer = child.stdin.take().unwrap();
        let mut reader = FrameReader::new(BufReader::new(child.stdout.take().unwrap()));
        let (outgoing, messages) = mpsc::sync_channel(32);
        let (frames, incoming) = mpsc::sync_channel(32);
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
        Ok(Self {
            child,
            outgoing,
            incoming,
        })
    }

    fn queue(&self, frame: Obj) -> io::Result<()> {
        self.outgoing
            .try_send(frame)
            .map_err(|_| io::Error::other("Language server unavailable"))
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = kill_process_group(Pid::from_child(&self.child), Signal::KILL);
            let _ = self.child.wait();
        }
    }
}

fn rpc(method: &str, params: Obj, id: Option<i32>) -> Obj {
    let mut frame = obj([
        ("jsonrpc", "2.0".into()),
        ("method", method.into()),
        ("params", params.into()),
    ]);
    if let Some(id) = id {
        frame.insert("id", id.into());
    }
    frame
}

fn initialize(root: &str, propertee: bool) -> Obj {
    let mut document = obj([
        (
            "publishDiagnostics",
            obj([("versionSupport", true.into())]).into(),
        ),
        ("completion", Obj::new().into()),
    ]);
    if propertee {
        document.insert("definition", obj([("linkSupport", true.into())]).into());
        document.insert("formatting", Obj::new().into());
        document.insert(
            "hover",
            obj([(
                "contentFormat",
                vec![Value::from("plaintext"), Value::from("markdown")].into(),
            )])
            .into(),
        );
        let parameter = obj([("labelOffsetSupport", true.into())]);
        let signature = obj([("parameterInformation", parameter.into())]);
        document.insert(
            "signatureHelp",
            obj([("signatureInformation", signature.into())]).into(),
        );
        let strings = |s: &[&str]| Value::array(s.iter().map(|s| Value::string(*s)).collect());
        document.insert(
            "semanticTokens",
            obj([
                ("requests", obj([("full", true.into())]).into()),
                ("tokenTypes", strings(&semantic::TOKEN_TYPES)),
                ("tokenModifiers", strings(&semantic::TOKEN_MODIFIERS)),
                ("formats", strings(&["relative"])),
            ])
            .into(),
        );
    }
    obj([
        ("processId", Value::Int(std::process::id().into())),
        ("rootUri", root.into()),
        (
            "capabilities",
            obj([("textDocument", document.into())]).into(),
        ),
    ])
}

#[derive(Default)]
struct Inbox {
    revision: u64,
    sync: Sync,
    replies: VecDeque<Obj>,
    diagnostic: Option<Obj>,
    expecting: Option<Instant>,
}

#[derive(Default, PartialEq)]
enum Sync {
    #[default]
    Current,
    Editing,
    Flush,
}

pub(super) struct Server {
    wire: Option<Transport>,
    opening: Receiver<io::Result<Option<Transport>>>,
    root: String,
    propertee: bool,
    deadline: Instant,
    sequence: i32,
    requests: HashMap<i32, String>,
    inboxes: HashMap<String, Inbox>,
    pub ready: bool,
    pub closed: bool,
    pub completion: bool,
    pub legend: Option<semantic::Legend>,
    pub signature_help: bool,
    actions: [bool; 3],
}

impl Server {
    pub fn start(command: Command, root: String, propertee: bool, probe: bool) -> Shared {
        // A runtime may be a slow Java launcher, or not offer --lsp. Never
        // block an edit or pass it a document while checking its help.
        let (tx, opening) = mpsc::channel();
        thread::spawn(move || {
            if probe {
                let path = std::path::Path::new(command.get_program());
                if !crate::runtime::runtime_options(path, || false).is_ok_and(|o| o.lsp) {
                    let _ = tx.send(Ok(None));
                    return;
                }
            }
            let _ = tx.send(Transport::new(command).map(Some));
        });
        Rc::new(RefCell::new(Self {
            wire: None,
            opening,
            root,
            propertee,
            deadline: Instant::now() + Duration::from_secs(10),
            sequence: 1,
            requests: HashMap::new(),
            inboxes: HashMap::new(),
            ready: false,
            closed: false,
            completion: true,
            legend: None,
            signature_help: false,
            actions: [false; 3],
        }))
    }

    pub fn register(&mut self, uri: &str, revision: u64) {
        self.inboxes.insert(
            uri.to_owned(),
            Inbox {
                revision,
                ..Inbox::default()
            },
        );
    }

    pub fn unregister(&mut self, uri: &str) {
        self.inboxes.remove(uri);
        self.requests.retain(|_, dest| dest != uri);
    }

    pub fn pending(&self, uri: &str) -> bool {
        self.closed
            || self.inboxes.get(uri).is_some_and(|q| {
                !q.replies.is_empty()
                    || q.diagnostic.is_some()
                    || q.expecting
                        .is_some_and(|deadline| deadline > Instant::now())
            })
    }

    pub fn edited(&mut self, uri: &str) {
        if let Some(q) = self.inboxes.get_mut(uri) {
            q.sync = Sync::Editing;
        }
    }

    pub fn flush_requested(&self, uri: &str) -> bool {
        self.inboxes.get(uri).is_some_and(|q| q.sync == Sync::Flush)
    }

    // An import lookup must see changes in other tabs even if the user
    // switched tabs before the normal didChange debounce elapsed.
    pub fn modules_current(&mut self) -> bool {
        let mut current = true;
        for q in self.inboxes.values_mut() {
            if q.sync != Sync::Current {
                q.sync = Sync::Flush;
                current = false;
            }
        }
        current
    }

    pub fn synced(&mut self, uri: &str, revision: u64) {
        if let Some(q) = self.inboxes.get_mut(uri) {
            q.revision = revision;
            q.sync = Sync::Current;
            q.diagnostic = None;
            q.expecting = Some(Instant::now() + Duration::from_secs(3));
        }
    }

    pub fn saved(&mut self, uri: &str) -> io::Result<()> {
        self.notify(
            "textDocument/didSave",
            obj([("textDocument", obj([("uri", uri.into())]).into())]),
        )?;
        // ProperTee rechecks importers as well. Their notifications may arrive
        // after the saved document's even if the editor is otherwise idle.
        let deadline = Instant::now() + Duration::from_secs(3);
        for q in self.inboxes.values_mut() {
            q.expecting = Some(deadline);
        }
        Ok(())
    }

    // Each newly opened document queues its full source and a tokens request.
    // Leave room for typing and saves when restoring many tabs at once.
    pub fn can_open(&self) -> bool {
        self.requests.len() < 8
    }

    pub fn supports(&self, action: Action) -> bool {
        let [definition, formatting, hover] = self.actions;
        match action {
            Action::Definition(_) => definition,
            Action::Format => formatting,
            Action::Hover(_) => hover,
        }
    }

    fn queue(&self, frame: Obj) -> io::Result<()> {
        self.wire
            .as_ref()
            .ok_or_else(|| io::Error::other("Language server disconnected"))?
            .queue(frame)
    }

    pub fn notify(&self, method: &str, params: Obj) -> io::Result<()> {
        self.queue(rpc(method, params, None))
    }

    pub fn request(&mut self, uri: &str, method: &str, params: Obj) -> io::Result<i32> {
        self.sequence += 1;
        self.queue(rpc(method, params, Some(self.sequence)))?;
        self.requests.insert(self.sequence, uri.to_owned());
        Ok(self.sequence)
    }

    pub fn forget(&mut self, id: i32) {
        self.requests.remove(&id);
    }

    fn dispatch(&mut self, frame: Obj) -> io::Result<()> {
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
            return self.queue(reply);
        }
        if method == Some("textDocument/publishDiagnostics") {
            let params = as_map(frame.get("params"));
            let Some(q) = params
                .get("uri")
                .and_then(Value::as_str)
                .and_then(|uri| self.inboxes.get_mut(uri))
            else {
                return Ok(());
            };
            if !matches!(params.get("version"), Some(Value::Int(v)) if *v != q.revision as i64) {
                q.diagnostic = Some(frame);
                q.expecting = None;
            }
        } else if method.is_none() {
            let id = int_or_zero(frame.get("id"));
            if id == 1 && !self.ready {
                if let Some(error) = frame.get("error") {
                    let detail = as_map(Some(error));
                    let message = detail
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Language server initialization failed");
                    return Err(io::Error::other(message));
                }
                if self.propertee {
                    let caps = as_map(as_map(frame.get("result")).get("capabilities"));
                    self.completion = caps.get("completionProvider").is_some();
                    self.legend = semantic::Legend::from_provider(&as_map(
                        caps.get("semanticTokensProvider"),
                    ));
                    self.signature_help = caps.get("signatureHelpProvider").is_some();
                    self.actions = [
                        "definitionProvider",
                        "documentFormattingProvider",
                        "hoverProvider",
                    ]
                    .map(|key| matches!(caps.get(key), Some(Value::Bool(true) | Value::Object(_))));
                }
                self.notify("initialized", Obj::new())?;
                self.ready = true;
                return Ok(());
            }
            if let Some(q) = self
                .requests
                .remove(&id)
                .and_then(|uri| self.inboxes.get_mut(&uri))
            {
                q.replies.push_back(frame);
            }
        }
        Ok(())
    }

    pub fn next(&mut self, uri: &str) -> io::Result<Option<Obj>> {
        if !self.ready && Instant::now() > self.deadline {
            return Err(io::Error::other("Language server startup timed out"));
        }
        if self.wire.is_none() {
            match self.opening.try_recv() {
                Ok(result) => match result? {
                    Some(wire) => {
                        wire.queue(rpc(
                            "initialize",
                            initialize(&self.root, self.propertee),
                            Some(1),
                        ))?;
                        self.wire = Some(wire);
                    }
                    None => self.closed = true,
                },
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(io::Error::other("Language server startup failed"))
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            return Ok(None);
        }
        for _ in 0..32 {
            match self.wire.as_ref().unwrap().incoming.try_recv() {
                Ok(frame) => self.dispatch(frame)?,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(_) => return Err(io::Error::other("Language server disconnected")),
            }
        }
        Ok(self
            .inboxes
            .get_mut(uri)
            .and_then(|q| q.replies.pop_front().or_else(|| q.diagnostic.take())))
    }

    pub fn close(&mut self) {
        self.closed = true;
        self.wire = None;
        self.inboxes.clear();
        self.requests.clear();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // A propertee2 server exits cleanly only after shutdown followed by exit.
        let Some(wire) = &mut self.wire else { return };
        if !self.ready || !self.propertee {
            return;
        }
        let limit = Instant::now() + Duration::from_millis(200);
        let id = self.sequence + 1;
        if wire.queue(rpc("shutdown", Obj::new(), Some(id))).is_err() {
            return;
        }
        while let Some(wait) = limit.checked_duration_since(Instant::now()) {
            let Ok(frame) = wire.incoming.recv_timeout(wait) else {
                break;
            };
            if int_or_zero(frame.get("id")) == id {
                let _ = wire.queue(rpc("exit", Obj::new(), None));
                while Instant::now() < limit && matches!(wire.child.try_wait(), Ok(None)) {
                    thread::sleep(Duration::from_millis(2));
                }
                return;
            }
        }
    }
}
