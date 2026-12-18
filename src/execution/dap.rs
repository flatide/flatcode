//! Stdio Debug Adapter Protocol client shared by the supported runtimes.
use super::external::{python_path, Output};
use super::progress::Progress;
use super::{clipped, Control, DebugCommand, Kind, Location, Notice, Pause, Request};
use crate::language::Language;
use propertee_cli::dap_wire::{as_list, as_map, encode_frame, int_or_zero, obj, FrameReader};
use propertee_core::value::{Obj, Value};
use std::collections::{BTreeSet, VecDeque};
use std::io::{self, BufReader, Write};
use std::path::Path;
use std::process::{ChildStdin, ChildStdout, Command};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

pub(super) fn adapter(
    language: Language,
    interpreter: &Path,
    directory: &Path,
) -> io::Result<Command> {
    let key = match language {
        Language::Python => "FLATCODE_PYTHON_DAP",
        Language::Bash => "FLATCODE_BASH_DAP",
        Language::Csh => "FLATCODE_CSH_DAP",
        Language::Tcsh => "FLATCODE_TCSH_DAP",
        _ => unreachable!(),
    };
    if let Ok(value) = std::env::var(key) {
        let args = shlex::split(&value)
            .ok_or_else(|| io::Error::other(format!("Invalid quoting in {key}")))?;
        if let Some((program, args)) = args.split_first() {
            let mut cmd = Command::new(program);
            cmd.args(args);
            return Ok(cmd);
        }
    }
    if language == Language::Python {
        let mut cmd = Command::new(interpreter);
        cmd.args(["-m", "debugpy.adapter"]);
        return Ok(cmd);
    }
    let mut cmd = Command::new(Language::Python.interpreter());
    cmd.args(["-I", "-S", "-B", "-c", include_str!("shell_dap.py")])
        .arg(interpreter)
        .arg(directory)
        .arg(if language == Language::Bash {
            "bash"
        } else {
            "tcsh"
        });
    Ok(cmd)
}

fn string<'a>(object: &'a Obj, key: &str) -> &'a str {
    object.get(key).and_then(Value::as_str).unwrap_or_default()
}

// ProperTee uses one-based DAP thread ids. A worker can have the same
// title as the main thread or a worker in another multi block.
fn progress_id(body: &Obj) -> Option<u32> {
    let id = string(body, "progressId").strip_prefix("thread-")?;
    if !matches!(id.as_bytes().first(), Some(b'1'..=b'9')) {
        return None;
    }
    id.parse().ok()
}

fn consume_progress(frame: &Obj, progress: &Progress) -> bool {
    let event = string(frame, "event");
    if !matches!(event, "progressStart" | "progressUpdate" | "progressEnd")
        || string(frame, "type") != "event"
    {
        return false;
    }
    let body = as_map(frame.get("body"));
    if let Some(id) = progress_id(&body) {
        match event {
            "progressStart" => progress.start(id, string(&body, "title"), string(&body, "message")),
            "progressUpdate" => {
                if let Some(message) = body.get("message").and_then(Value::as_str) {
                    progress.update(id, message);
                }
            }
            _ => progress.end(id),
        }
    }
    true
}

struct Client<'a> {
    stdin: ChildStdin,
    frames: Receiver<io::Result<Obj>>,
    pending: VecDeque<Obj>,
    sequence: i32,
    output: &'a Output<'a>,
}

struct PausedFrame {
    id: i32,
    stack: Vec<String>,
    finished: bool,
}

impl Client<'_> {
    fn output_event(&self, frame: &Obj) -> io::Result<()> {
        let body = as_map(frame.get("body"));
        if string(&body, "category") == "telemetry" {
            return Ok(());
        }
        let stderr = string(&body, "category") == "stderr";
        for line in string(&body, "output").split_terminator('\n') {
            self.output.line(&clipped(line), stderr)?;
        }
        Ok(())
    }

    fn send(&mut self, command: &str, args: Obj) -> io::Result<()> {
        self.sequence += 1;
        self.stdin.write_all(&encode_frame(&obj([
            ("seq", self.sequence.into()),
            ("type", "request".into()),
            ("command", command.into()),
            ("arguments", args.into()),
        ])))
    }

    // Events may arrive before the response to any request. Stream output immediately
    // and preserve the order of stop and exit events for the main session loop.
    fn exchange(&mut self, command: &str, args: Obj) -> io::Result<Obj> {
        self.send(command, args)?;
        loop {
            let frame = self
                .frames
                .recv()
                .map_err(|_| io::Error::other("debug adapter disconnected"))??;
            match string(&frame, "type") {
                "event" if string(&frame, "event") == "output" => self.output_event(&frame)?,
                "event" => self.pending.push_back(frame),
                "response" if int_or_zero(frame.get("request_seq")) == self.sequence => {
                    return Ok(frame);
                }
                _ => {}
            }
        }
    }

    fn request(&mut self, command: &str, args: Obj) -> io::Result<Obj> {
        Ok(as_map(self.exchange(command, args)?.get("body")))
    }

    fn breakpoints(&mut self, source: Option<&str>, lines: &BTreeSet<u32>) -> io::Result<()> {
        let points = lines
            .iter()
            .map(|&line| obj([("line", Value::Int(i64::from(line)))]).into())
            .collect::<Vec<_>>();
        self.request(
            "setBreakpoints",
            obj([
                (
                    "source",
                    obj([("path", source.unwrap_or(self.output.program).into())]).into(),
                ),
                ("breakpoints", points.into()),
            ]),
        )?;
        Ok(())
    }

    fn expression(
        &mut self,
        frame: &PausedFrame,
        source: String,
    ) -> io::Result<Result<String, String>> {
        let response = self.exchange(
            "evaluate",
            obj([
                ("frameId", frame.id.into()),
                ("context", "repl".into()),
                ("expression", source.into()),
            ]),
        )?;
        let result = if response.get("success").and_then(Value::as_bool) == Some(false) {
            Err(string(&response, "message").to_owned())
        } else {
            Ok(string(&as_map(response.get("body")), "result").to_owned())
        };
        Ok(result)
    }

    fn evaluate(&mut self, frame: &PausedFrame, source: String) -> io::Result<()> {
        let result = self.expression(frame, source)?;
        let inspector = self.inspector(frame)?;
        self.output
            .events
            .send(Notice::Evaluated(result, inspector.into()))
            .map_err(|_| io::Error::other("debug session closed"))
    }

    fn inspector(&mut self, frame: &PausedFrame) -> io::Result<Vec<String>> {
        let scopes = self.request("scopes", obj([("frameId", frame.id.into())]))?;
        let mut inspector = Vec::new();
        for scope in as_list(scopes.get("scopes")) {
            let scope = as_map(Some(&scope));
            if frame.finished && string(&scope, "name") == "Locals" {
                continue;
            }
            let reference = int_or_zero(scope.get("variablesReference"));
            let variables =
                self.request("variables", obj([("variablesReference", reference.into())]))?;
            let mut vars = as_list(variables.get("variables"));
            if let Some(plan) = self.output.final_frame.filter(|_| frame.finished) {
                vars.retain(|var| string(&as_map(Some(var)), "name") != plan.scratch);
            }
            inspector.push(format!("{} ({})", string(&scope, "name"), vars.len()));
            for var in vars {
                let var = as_map(Some(&var));
                inspector.push(clipped(&format!(
                    "  {} = {}",
                    string(&var, "name"),
                    string(&var, "value")
                )));
            }
        }
        inspector.extend_from_slice(&frame.stack);
        Ok(inspector)
    }

    fn pause(
        &mut self,
        thread_id: i32,
        body: &Obj,
        first: bool,
        request: &Request,
    ) -> io::Result<Option<PausedFrame>> {
        let stack = self.request("stackTrace", obj([("threadId", thread_id.into())]))?;
        let frames = as_list(stack.get("stackFrames"));
        let top = as_map(frames.first());
        let location = |frame: &Obj| -> io::Result<Location> {
            let source = as_map(frame.get("source"));
            let path = string(&source, "path");
            let path = if path == self.output.program {
                self.output.entry
            } else {
                path
            };
            Location::reported(
                path,
                int_or_zero(frame.get("line")),
                int_or_zero(frame.get("column")).saturating_sub(1),
            )
            .ok_or_else(|| io::Error::other("debug adapter returned no source location"))
        };
        let at = location(&top)?;
        let id = int_or_zero(top.get("id"));
        if let Some(plan) = self
            .output
            .final_frame
            .filter(|plan| at.source == self.output.entry && plan.contains(at.line, at.column))
        {
            let frame = PausedFrame {
                id,
                stack: Vec::new(),
                finished: true,
            };
            if plan.show_result {
                let implicit = plan.fallthrough(at.line);
                let name = if implicit { "result" } else { &plan.scratch };
                // We are holding the frame before exit, so the adapter has not
                // emitted its final line yet. New adapters already return JSON
                // for evaluate. Applying JSON_FORMAT again would quote it twice.
                let expression = if self.output.dap_show_result {
                    name.to_owned()
                } else {
                    format!("JSON_FORMAT({name})")
                };
                let json = match self.expression(&frame, expression)? {
                    Ok(json) => json,
                    Err(e) if implicit && e.contains("Variable 'result' is not defined") => {
                        "{}".into()
                    }
                    Err(e) => return Err(io::Error::other(e)),
                };
                self.output.line(&json, false)?;
            }
            self.output
                .events
                .send(Notice::Ready)
                .map_err(|_| io::Error::other("debug session closed"))?;
            return Ok(Some(frame));
        }
        if request.kind == Kind::Run {
            // Ordinary runs ignore user debug statements, including in imports.
            self.request("continue", obj([("threadId", thread_id.into())]))?;
            return Ok(None);
        }
        let mut stack = vec!["Call stack".into()];
        for frame in frames {
            let frame = as_map(Some(&frame));
            let Ok(loc) = location(&frame) else { continue };
            stack.push(format!(
                "  {}  {}:{}:{}",
                string(&frame, "name"),
                loc.source,
                loc.line,
                loc.column + 1
            ));
        }
        let threads = self.request("threads", Obj::new())?;
        let thread = as_list(threads.get("threads"))
            .into_iter()
            .map(|t| as_map(Some(&t)))
            .find(|t| int_or_zero(t.get("id")) == thread_id)
            .map_or_else(|| thread_id.to_string(), |t| string(&t, "name").to_owned());
        let reason = match string(body, "reason") {
            _ if string(body, "description") == "debug statement" => "debug",
            "exception" => "exception",
            "entry" => "entry",
            _ if first && !request.language.is_script() => "entry",
            "step" => "step",
            _ => "breakpoint",
        };
        // Show original source, never the private return assignment.
        let description = string(body, "description");
        let original = self
            .output
            .final_frame
            .filter(|plan| at.source == self.output.entry && description.contains(&plan.scratch))
            .and_then(|_| request.text.lines().nth(at.line as usize - 1));
        stack.push(clipped(original.map(str::trim).unwrap_or(description)));
        let frame = PausedFrame {
            id,
            stack,
            finished: false,
        };
        let inspector = self.inspector(&frame)?;
        self.output
            .events
            .send(Notice::Pause(Pause {
                at,
                thread,
                reason,
                inspector: inspector.into(),
            }))
            .map_err(|_| io::Error::other("debug session closed"))?;
        Ok(Some(frame))
    }

    // debugpy defers the launch response until configurationDone. Its
    // initialized event, not the response, is the signal to send breakpoints.
    fn wait_initialized(&mut self) -> io::Result<()> {
        if let Some(index) = self
            .pending
            .iter()
            .position(|f| string(f, "event") == "initialized")
        {
            self.pending.remove(index);
            return Ok(());
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let frame = self
                .frames
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .map_err(|err| io::Error::other(format!("Waiting for DAP initialized: {err}")))??;
            if string(&frame, "type") == "event" {
                match string(&frame, "event") {
                    "initialized" => return Ok(()),
                    "output" => self.output_event(&frame)?,
                    "terminated" | "exited" => {
                        return Err(io::Error::other(
                            "debug adapter exited before initialization",
                        ))
                    }
                    _ => self.pending.push_back(frame),
                }
            }
        }
    }

    fn launch(&mut self, request: &Request) -> io::Result<()> {
        let adapter = match request.language {
            Language::Python => "debugpy",
            Language::Bash => "bash",
            Language::Tcsh | Language::Csh => "tcsh-tdb",
            _ => "propertee2",
        };
        let mut initialize = obj([
            ("adapterID", adapter.into()),
            ("pathFormat", "path".into()),
            ("linesStartAt1", true.into()),
            ("columnsStartAt1", true.into()),
            ("supportsRunInTerminalRequest", false.into()),
        ]);
        if !request.language.is_script() {
            initialize.insert("supportsProgressReporting", true.into());
        }
        self.request("initialize", initialize)?;
        let root = request
            .root
            .to_str()
            .ok_or_else(|| io::Error::other("debug adapter requires a UTF-8 working directory"))?;
        let args = request
            .options
            .script_args
            .iter()
            .cloned()
            .map(Value::from)
            .collect::<Vec<_>>();
        let mut launch = obj([
            ("program", self.output.program.into()),
            ("args", args.into()),
            ("stopOnEntry", (request.kind == Kind::Debug).into()),
        ]);
        if request.language.is_script() {
            launch.insert("cwd", root.into());
            if request.language == Language::Python {
                launch.insert("console", "internalConsole".into());
                launch.insert("redirectOutput", true.into());
                launch.insert("subProcess", false.into());
                if self.output.program != self.output.entry {
                    let paths = python_path(&request.root)?;
                    launch.insert(
                        "env",
                        obj([("PYTHONPATH", paths.to_string_lossy().into_owned().into())]).into(),
                    );
                }
            }
        } else {
            launch.insert("moduleRoot", root.into());
            launch.insert("props", request.options.props.clone().into());
        }
        self.send("launch", launch)?;
        if request.language.is_script() {
            self.wait_initialized()?;
        }
        Ok(())
    }

    fn session(&mut self, request: &Request, commands: Receiver<Control>) -> io::Result<i32> {
        self.launch(request)?;
        let debug = request.kind == Kind::Debug;
        let temporary_entry = debug && !request.language.is_script();
        // ProperTee 0.5.1 ignores stopOnEntry. Temporary breakpoints find the first
        // executable line even when a newer runtime accepts syntax unknown to the editor.
        let mut entry_breaks = request.breaks.get(&None).cloned().unwrap_or_default();
        if debug {
            for (source, lines) in &request.breaks {
                if let Some(path) = source.as_deref() {
                    if request.language.is_script()
                        && Language::of(Some(Path::new(path))) != request.language
                    {
                        continue;
                    }
                    self.breakpoints(Some(path), lines)?;
                }
            }
        }
        if temporary_entry {
            let entry_points = request
                .text
                .lines()
                .enumerate()
                .filter(|(_, line)| !line.trim().is_empty())
                .map(|(i, _)| (i + 1) as u32)
                .collect();
            self.breakpoints(None, &entry_points)?;
        } else if !entry_breaks.is_empty() && debug {
            self.breakpoints(None, &entry_breaks)?;
        }
        self.request("configurationDone", Obj::new())?;
        let mut first = debug;
        let mut thread_id = 0;
        let mut paused = None;
        let mut exit_code = 0;
        loop {
            while let Ok(control) = commands.try_recv() {
                match control {
                    Control::Inspect => {} // Only sent after the final stop.
                    Control::Resume(DebugCommand::Quit) => return Ok(0),
                    Control::Resume(cmd) => {
                        paused = None;
                        let name = match cmd {
                            DebugCommand::Continue => "continue",
                            DebugCommand::StepInto => "stepIn",
                            DebugCommand::StepOver => "next",
                            DebugCommand::StepOut => "stepOut",
                            DebugCommand::Quit => unreachable!(),
                        };
                        self.request(name, obj([("threadId", thread_id.into())]))?;
                    }
                    Control::Evaluate(source) => {
                        if let Some(frame) = &paused {
                            self.evaluate(frame, source)?;
                        }
                    }
                    Control::Breakpoints(source, lines) => {
                        if source.is_some() || !first || !temporary_entry {
                            self.breakpoints(source.as_deref(), &lines)?;
                        } else {
                            entry_breaks = lines;
                        }
                    }
                }
            }
            let frame = match self.pending.pop_front() {
                Some(frame) => frame,
                None => match self.frames.recv_timeout(Duration::from_millis(20)) {
                    Ok(frame) => frame?,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(io::Error::other("debug adapter disconnected"))
                    }
                },
            };
            match string(&frame, "event") {
                "output" => self.output_event(&frame)?,
                "stopped" => {
                    if first && temporary_entry {
                        self.breakpoints(None, &entry_breaks)?;
                    }
                    let body = as_map(frame.get("body"));
                    thread_id = int_or_zero(body.get("threadId"));
                    paused = self.pause(thread_id, &body, first, request)?;
                    first = false;
                    if let Some(frame) = paused.as_ref().filter(|frame| frame.finished) {
                        // No more stepping. Sleep until Evaluate, a rerun or close.
                        while let Ok(control) = commands.recv() {
                            match control {
                                Control::Inspect => {
                                    let vars = self.inspector(frame)?;
                                    self.output
                                        .events
                                        .send(Notice::Inspected(vars.into()))
                                        .map_err(|_| io::Error::other("debug session closed"))?;
                                }
                                Control::Evaluate(source) => self.evaluate(frame, source)?,
                                Control::Resume(_) => break,
                                Control::Breakpoints(..) => {}
                            }
                        }
                        return Ok(0);
                    }
                }
                "exited" => exit_code = int_or_zero(as_map(frame.get("body")).get("exitCode")),
                "terminated" => return Ok(exit_code),
                _ => {}
            }
        }
    }
}

pub(super) fn debug(
    stdin: ChildStdin,
    stdout: ChildStdout,
    request: &Request,
    output: &Output<'_>,
    commands: Receiver<Control>,
    kill: &impl Fn(),
) -> io::Result<Option<i32>> {
    thread::scope(|scope| {
        let (tx, frames) = mpsc::sync_channel(8);
        let progress = (!request.language.is_script()).then_some(request.progress.as_ref());
        scope.spawn(move || {
            let mut reader = FrameReader::new(BufReader::new(stdout));
            loop {
                let frame = match reader.read_message() {
                    // A tight loop can report thousands of changes during a single
                    // request. Keep only the latest per thread, even during evaluate.
                    Ok(Some(frame)) if progress.is_some_and(|p| consume_progress(&frame, p)) => {
                        continue;
                    }
                    Ok(Some(frame))
                        if string(&frame, "type") == "response"
                            // An invalid expression is a normal reply to the REPL.
                            && string(&frame, "command") != "evaluate"
                            && frame.get("success").and_then(Value::as_bool) == Some(false) =>
                    {
                        Err(io::Error::other(format!(
                            "DAP {} failed: {}",
                            string(&frame, "command"),
                            string(&frame, "message")
                        )))
                    }
                    Ok(Some(frame)) => Ok(frame),
                    Ok(None) => break,
                    Err(e) => Err(io::Error::other(format!("invalid DAP frame: {e:?}"))),
                };
                let failed = frame.is_err();
                if tx.send(frame).is_err() || failed {
                    break;
                }
            }
        });
        let result = Client {
            stdin,
            frames,
            pending: VecDeque::new(),
            sequence: 0,
            output,
        }
        .session(request, commands);
        // Release a reader waiting on a partial frame even when the adapter fails or hangs.
        kill();
        result.map(Some)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_routes_by_dap_id_even_when_a_worker_is_named_main() {
        let progress = Progress::default();
        let event = |name: &str, id: &str, message: Option<&str>| {
            let mut body = obj([("progressId", id.into())]);
            if name == "progressStart" {
                body.insert("title", "main".into());
            }
            if let Some(text) = message {
                body.insert("message", text.into());
            }
            let frame = obj([
                ("type", "event".into()),
                ("event", name.into()),
                ("body", body.into()),
            ]);
            consume_progress(&frame, &progress)
        };
        assert!(!event("stopped", "thread-1", None));
        assert!(event("progressStart", "thread-1", Some("preparing")));
        assert!(event("progressStart", "thread-12", Some("복사")));
        assert!(event("progressUpdate", "thread-1", Some("running")));
        assert!(event("progressUpdate", "thread-12", Some("완료")));
        let current = progress.snapshot().unwrap();
        assert_eq!(current.main.as_deref(), Some("running"));
        assert_eq!(current.workers.len(), 1);
        let worker = &current.workers[0];
        assert_eq!(worker.id, 12);
        assert_eq!(worker.key, "main");
        assert_eq!(worker.message, "완료");
        assert!(!worker.ended);
        assert!(event("progressEnd", "thread-12", None));
        let done = progress.snapshot().unwrap();
        assert!(done.workers[0].ended);
        assert_eq!(done.workers[0].message, "완료");
        assert_eq!(done.main.as_deref(), Some("running"));
    }

    #[test]
    fn malformed_progress_ids_cannot_alias_a_thread() {
        for id in [
            "thread-0",
            "thread-01",
            "thread-+1",
            "thread-4294967296",
            "task-1",
            "",
        ] {
            assert_eq!(progress_id(&obj([("progressId", id.into())])), None, "{id}");
        }
    }
}
