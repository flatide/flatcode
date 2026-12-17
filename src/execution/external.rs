//! Run the current buffer in an isolated runtime process; only stdin/stdout carry DAP.
use super::final_frame::FinalFrame;
use super::{dap, AbortHandle, Control, Kind, Location, Notice, Request, State, LINE_BYTES};
use crate::runtime::{diagnostic_location, runtime_options, Temporary};
use propertee_core::value::{format, Value};
use rustix::process::{kill_process_group, Pid, Signal};
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub(super) struct Output<'a> {
    pub events: &'a SyncSender<Notice>,
    pub program: &'a str,
    pub entry: &'a str,
    diagnostic: Mutex<Option<Location>>,
    pub final_frame: Option<&'a FinalFrame>,
    pub dap_show_result: bool,
}

impl Output<'_> {
    pub fn line(&self, line: &str, stderr: bool) -> io::Result<()> {
        let prefix = if stderr { "[stderr] " } else { "" };
        let mut line = format!("{prefix}{}", line.trim_end_matches('\r'));
        if let Some(mut at) = diagnostic_location(&line, self.entry) {
            // A snapshot is temporary. Its diagnostic always refers to the entry buffer.
            if at.source == self.program {
                line = line.replacen(self.program, self.entry, 1);
                self.entry.clone_into(&mut at.source);
            }
            *self.diagnostic.lock().unwrap() = Some(at);
        }
        self.events
            .send(Notice::Line(line))
            .map_err(|_| io::Error::other("output closed"))
    }

    fn drain(&self, pipe: impl Read, stderr: bool, full_line: bool) -> io::Result<()> {
        let mut pipe = BufReader::new(pipe);
        let mut line = Vec::new();
        let mut truncated = false;
        loop {
            let bytes = pipe.fill_buf()?;
            let eof = bytes.is_empty();
            let newline = bytes.iter().position(|b| *b == b'\n');
            let len = newline.unwrap_or(bytes.len());
            let keep = if full_line {
                len
            } else {
                len.min(LINE_BYTES.saturating_sub(line.len()))
            };
            line.extend_from_slice(&bytes[..keep]);
            truncated |= keep < len;
            if newline.is_some() || (eof && !line.is_empty()) {
                let mut text = String::from_utf8_lossy(&line).into_owned();
                if truncated {
                    text.truncate(text.floor_char_boundary(LINE_BYTES - '…'.len_utf8()));
                    text.push('…');
                }
                self.line(&text, stderr)?;
                line.clear();
                truncated = false;
            }
            if eof {
                return Ok(());
            }
            pipe.consume(len + usize::from(newline.is_some()));
        }
    }
}

pub(super) fn run(
    request: Request,
    runtime: &Path,
    events: SyncSender<Notice>,
    cancel: AbortHandle,
    commands: Receiver<Control>,
) {
    let result = execute(&request, runtime, &events, &cancel, commands);
    let (state, summary) = if cancel.is_aborted() {
        (State::Stopped, Some("Execution stopped".into()))
    } else {
        match result {
            Ok((0, _)) => (State::Finished, None),
            Ok((code, at)) => (
                State::Failed(at),
                Some(format!("[stderr] Runtime exited with status {code}")),
            ),
            Err(e) => (
                State::Failed(None),
                Some(format!("{}: {e}", runtime.display())),
            ),
        }
    };
    let _ = events.send(Notice::End(state, summary));
}

fn execute(
    request: &Request,
    runtime: &Path,
    events: &SyncSender<Notice>,
    cancel: &AbortHandle,
    commands: Receiver<Control>,
) -> io::Result<(i32, Option<Location>)> {
    let debug = request.kind == Kind::Debug;
    let options = if !request.options.result_only && (!debug || request.options.show_shell) {
        runtime_options(runtime, || cancel.is_aborted()).unwrap_or_default()
    } else {
        Default::default()
    };
    let shell_supported = !request.options.show_shell || options.dap_show_shell;
    if debug && !shell_supported {
        return Err(io::Error::other(
            "External debugger does not advertise --show-shell. Update ProperTee or turn off --show-shell.",
        ));
    }
    // Keep the native CLI for flags that the adapter cannot implement.
    let frame = if debug || (options.dap && shell_supported) {
        FinalFrame::prepare(request, !debug && options.show_result)
    } else {
        None
    };
    let use_dap = debug || frame.is_some();
    let snapshot = Temporary::snapshot(frame.as_ref().map_or(&request.text, |f| &f.source))?;
    let path = snapshot
        .0
        .to_str()
        .ok_or_else(|| io::Error::other("runtime requires a UTF-8 snapshot path"))?;
    let output = Output {
        program: path,
        entry: &request.entry,
        events,
        diagnostic: Mutex::default(),
        final_frame: frame.as_ref(),
        dap_show_result: !debug && options.dap_show_result,
    };
    let mut cmd = Command::new(runtime);
    if use_dap {
        // These are server switches, not fields in the DAP launch request.
        if request.options.show_shell {
            cmd.arg("--show-shell");
        }
        if output.dap_show_result {
            cmd.arg("--show-result");
        }
        cmd.arg("--dap").stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null())
            .arg("--module-root")
            .arg(&request.root);
        if request.options.show_shell {
            cmd.arg("--show-shell");
        }
        if request.options.result_only {
            cmd.arg("--result-only");
        } else if options.show_result {
            cmd.arg("--show-result");
        }
        if !request.options.props.is_empty() {
            let props = format::json(&Value::object(request.options.props.clone()))
                .map_err(|e| io::Error::other(e.message))?;
            cmd.arg("-p").arg(props);
        }
        cmd.arg(path).args(&request.options.script_args);
    }
    if cancel.is_aborted() {
        return Err(io::Error::other("cancelled"));
    }
    let mut child = cmd
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let group = Arc::new(Mutex::new(Some(Pid::from_child(&child))));
    let kill = {
        let group = group.clone();
        move || {
            if let Some(pid) = *group.lock().unwrap() {
                let _ = kill_process_group(pid, Signal::KILL);
            }
        }
    };
    let _abort = cancel.on_abort(kill.clone());
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let result = thread::scope(|scope| {
        let errors = scope.spawn(|| output.drain(stderr, true, false));
        let result = if let Some(stdin) = child.stdin.take() {
            dap::debug(stdin, stdout, request, &output, commands, &kill)
        } else {
            output
                .drain(stdout, false, request.options.result_only)
                .map(|_| None)
        };
        if result.is_err() || use_dap {
            kill();
        }
        let stderr = errors
            .join()
            .map_err(|_| io::Error::other("stderr reader failed"))?;
        stderr?;
        result
    });
    // Serialize reaping with cancellation so a finished run can never signal a reused PID.
    let status = loop {
        {
            let mut group = group.lock().unwrap();
            if let Some(status) = child.try_wait()? {
                *group = None;
                break status;
            }
        }
        thread::sleep(Duration::from_millis(10));
    };
    let code = result?.unwrap_or_else(|| status.code().unwrap_or(1));
    Ok((code, output.diagnostic.into_inner().unwrap()))
}
