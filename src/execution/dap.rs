//! ProperTee's stdio Debug Adapter Protocol client.
use super::external::Output;
use super::{clipped, Control, DebugCommand, Location, Notice, Pause, Request};
use propertee_cli::dap_wire::{as_list, as_map, encode_frame, int_or_zero, obj, FrameReader};
use propertee_core::value::{Obj, Value};
use std::collections::{BTreeSet, VecDeque};
use std::io::{self, BufReader, Write};
use std::process::{ChildStdin, ChildStdout};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

fn string<'a>(object: &'a Obj, key: &str) -> &'a str {
    object.get(key).and_then(Value::as_str).unwrap_or_default()
}

struct Client<'a> {
    stdin: ChildStdin,
    frames: Receiver<io::Result<Obj>>,
    pending: VecDeque<Obj>,
    sequence: i32,
    output: &'a Output<'a>,
}

impl Client<'_> {
    fn output_event(&self, frame: &Obj) -> io::Result<()> {
        let body = as_map(frame.get("body"));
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
    fn request(&mut self, command: &str, args: Obj) -> io::Result<Obj> {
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
                    return Ok(as_map(frame.get("body")));
                }
                _ => {}
            }
        }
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

    fn pause(&mut self, thread_id: i32, body: &Obj, first: bool) -> io::Result<()> {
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
        let scopes = self.request(
            "scopes",
            obj([("frameId", int_or_zero(top.get("id")).into())]),
        )?;
        let mut inspector = Vec::new();
        for scope in as_list(scopes.get("scopes")) {
            let scope = as_map(Some(&scope));
            let reference = int_or_zero(scope.get("variablesReference"));
            let variables =
                self.request("variables", obj([("variablesReference", reference.into())]))?;
            let vars = as_list(variables.get("variables"));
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
        inspector.push("Call stack".into());
        for frame in frames {
            let frame = as_map(Some(&frame));
            let loc = location(&frame)?;
            inspector.push(format!(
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
            _ if first => "entry",
            "step" => "step",
            _ => "breakpoint",
        };
        inspector.push(clipped(string(body, "description")));
        self.output
            .events
            .send(Notice::Pause(Pause {
                at,
                thread,
                reason,
                inspector: inspector.into(),
            }))
            .map_err(|_| io::Error::other("debug session closed"))
    }

    fn session(&mut self, request: &Request, commands: Receiver<Control>) -> io::Result<i32> {
        self.request(
            "initialize",
            obj([
                ("adapterID", "propertee2".into()),
                ("linesStartAt1", true.into()),
                ("columnsStartAt1", true.into()),
            ]),
        )?;
        let root = request
            .root
            .to_str()
            .ok_or_else(|| io::Error::other("debug adapter requires a UTF-8 module root"))?;
        // Some adapters acknowledge launch only after configurationDone.
        self.send(
            "launch",
            obj([
                ("program", self.output.program.into()),
                ("moduleRoot", root.into()),
                (
                    "args",
                    request
                        .options
                        .script_args
                        .iter()
                        .cloned()
                        .map(Value::from)
                        .collect::<Vec<_>>()
                        .into(),
                ),
                ("props", request.options.props.clone().into()),
                ("stopOnEntry", true.into()),
            ]),
        )?;
        // ProperTee 0.5.1 ignores stopOnEntry. Temporary breakpoints find the first
        // executable line even when a newer runtime accepts syntax unknown to the editor.
        let mut entry_breaks = request.breaks.get(&None).cloned().unwrap_or_default();
        for (source, lines) in &request.breaks {
            if source.is_some() {
                self.breakpoints(source.as_deref(), lines)?;
            }
        }
        let entry_points = request
            .text
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
            .map(|(i, _)| (i + 1) as u32)
            .collect();
        self.breakpoints(None, &entry_points)?;
        self.request("configurationDone", Obj::new())?;
        let mut first = true;
        let mut thread_id = 0;
        let mut exit_code = 0;
        loop {
            while let Ok(control) = commands.try_recv() {
                match control {
                    Control::Resume(DebugCommand::Quit) => return Ok(0),
                    Control::Resume(cmd) => {
                        let name = match cmd {
                            DebugCommand::Continue => "continue",
                            DebugCommand::StepInto => "stepIn",
                            DebugCommand::StepOver => "next",
                            DebugCommand::StepOut => "stepOut",
                            DebugCommand::Quit => unreachable!(),
                        };
                        self.request(name, obj([("threadId", thread_id.into())]))?;
                    }
                    Control::Breakpoints(source, lines) => {
                        if source.is_some() || !first {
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
                    if first {
                        self.breakpoints(None, &entry_breaks)?;
                    }
                    let body = as_map(frame.get("body"));
                    thread_id = int_or_zero(body.get("threadId"));
                    self.pause(thread_id, &body, first)?;
                    first = false;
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
        scope.spawn(move || {
            let mut reader = FrameReader::new(BufReader::new(stdout));
            loop {
                let frame = match reader.read_message() {
                    Ok(Some(frame))
                        if string(&frame, "type") == "response"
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
