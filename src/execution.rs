use crate::buffer::display_width;
use crate::image_viewer::OutputImages;
use crate::language::script_source;
use propertee_cli::{args::Options, file_module_resolver::FileModuleResolver, java, stack, wiring};
use propertee_core::ast::StmtKind;
use propertee_core::coop::AbortHandle;
use propertee_core::interp::{BreakReason, Breakpoints, DebugCommand, DebugFrame, Sink};
use propertee_core::task::SimpleTaskRunner;
use propertee_core::value::format;
use propertee_core::{Engine, EngineError, HandlerOutcome, Outcome, TeeError, Value};
use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

mod dap;
mod external;
mod output;
pub use output::OutputHistory;

const OUTPUT_LINES: usize = 1000;
const LINE_BYTES: usize = 8192;
const DEBUG_RESULT_TAIL: &str = "<flatcode-result>";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Run,
    Debug,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Run => "Run",
            Self::Debug => "Debug",
        }
    }
}

pub fn pane_height(body: usize) -> usize {
    (body / 2).clamp(3, 12).min(body.saturating_sub(1))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub source: String,
    pub line: u32,
    pub column: u32, // zero-based character offset, as reported by the engine
}

impl Location {
    fn reported(source: &str, line: i32, column: i32) -> Option<Self> {
        (line > 0).then(|| Self {
            source: source.into(),
            line: line as u32,
            column: column.max(0) as u32,
        })
    }
}

pub struct Pause {
    pub at: Location,
    pub thread: String,
    pub reason: &'static str,
    pub inspector: Vec<String>,
}

fn clipped(s: &str) -> String {
    if s.len() <= LINE_BYTES {
        s.to_owned()
    } else {
        format!("{}…", &s[..s.floor_char_boundary(LINE_BYTES - 3)])
    }
}

// Inspecting a paused frame must not open a lazy FILE_LINES value (even inside an object).
fn inspect(value: &Value) -> String {
    let mut text = String::new();
    match format::json_with_unread(
        value,
        &mut text,
        |n, out| out.push_str(&format::number(n)),
        |path, out| out.push_str(&format!("<unread FILE_LINES({path:?})>")),
    ) {
        Ok(()) => clipped(&text),
        Err(e) => format!("<{}>", e.message),
    }
}

impl Pause {
    fn capture(frame: &dyn DebugFrame, first: bool) -> Self {
        let at = Location {
            source: frame.source_id().into(),
            line: frame.line(),
            column: frame.column(),
        };
        let mut inspector = Vec::new();
        for (label, vars) in [("Locals", frame.locals()), ("Globals", frame.globals())] {
            inspector.push(format!("{label} ({})", vars.len()));
            for (name, value) in vars.iter() {
                inspector.push(format!("  {name} = {}", inspect(value)));
            }
        }
        let calls = frame.call_stack();
        if !calls.is_empty() {
            inspector.push("Call stack".into());
            for site in calls.iter().rev() {
                inspector.push(format!(
                    "  {}  {}:{}:{}",
                    site.function,
                    site.source_id,
                    site.line,
                    site.column + 1
                ));
            }
        }
        for ret in frame.returns() {
            inspector.push(format!("{} returned {}", ret.function, inspect(&ret.value)));
        }
        inspector.push(format!(
            "{}:{}:{}  {}",
            at.source,
            at.line,
            at.column + 1,
            clipped(&frame.statement_text())
        ));
        let reason = match frame.reason() {
            BreakReason::DebugStatement => "debug",
            BreakReason::Breakpoint => "breakpoint",
            BreakReason::Step if first => "entry",
            BreakReason::Step => "step",
        };
        Self {
            at,
            thread: frame.thread_name().into(),
            reason,
            inspector,
        }
    }
}

pub enum State {
    Running,
    Paused(Pause),
    Stopping,
    Finished,
    Stopped,
    Failed(Option<Location>),
}

impl State {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused(_) => "paused",
            Self::Stopping => "stopping",
            Self::Finished => "finished",
            Self::Stopped => "stopped",
            Self::Failed(_) => "failed",
        }
    }
}

enum Notice {
    Line(String),
    Attached(Breakpoints),
    Pause(Pause),
    End(State, Option<String>),
}

fn sink(events: &SyncSender<Notice>, cancel: &AbortHandle, prefix: &'static str) -> Sink {
    let (events, cancel) = (events.clone(), cancel.clone());
    Box::new(move |line| {
        for part in line.split('\n') {
            if cancel.is_aborted() {
                break;
            }
            let line = format!("{prefix}{}", clipped(part.trim_end_matches('\r')));
            if events.send(Notice::Line(line)).is_err() {
                break;
            }
        }
    })
}

// The task runner writes whole lines or pieces of a long line, including its final newline.
struct ShellOutput {
    sink: Sink,
    pending: Vec<u8>,
}

impl Write for ShellOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            let line = part.strip_suffix(b"\n").unwrap_or(part);
            let complete = line.len() < part.len();
            // Once the clipped row is visible, discard further bytes up to its newline.
            if self.pending.len() <= LINE_BYTES {
                let keep = line.len().min(LINE_BYTES + 1 - self.pending.len());
                self.pending.extend_from_slice(&line[..keep]);
                if complete || self.pending.len() > LINE_BYTES {
                    (self.sink)(&String::from_utf8_lossy(&self.pending));
                }
            }
            if complete {
                self.pending.clear();
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn emit_json_result(value: &Value, events: &SyncSender<Notice>) -> Result<(), TeeError> {
    if let Some(found) = format::first_non_finite(value, "result")? {
        let what = if found.path == "result" {
            format!("the result is {}", found.number)
        } else {
            format!("the result contains {} at {}", found.number, found.path)
        };
        return Err(TeeError::new(format!(
            "{what}, which JSON cannot represent"
        )));
    }
    // Keep the entire JSON line, including when it is longer than an ordinary log row.
    let _ = events.send(Notice::Line(format::json(value)?));
    Ok(())
}

struct Request {
    kind: Kind,
    text: String,
    options: Options,
    entry: String,
    root: PathBuf,
    breaks: BTreeSet<u32>,
}

impl Request {
    fn execute(
        &self,
        engine: &Engine,
        events: &SyncSender<Notice>,
        cancel: &AbortHandle,
        commands: Receiver<Control>,
    ) -> Result<Option<String>, EngineError> {
        let out: Sink = if self.options.result_only {
            Box::new(|_| {})
        } else {
            sink(events, cancel, "")
        };
        let err = sink(events, cancel, "[stderr] ");
        if cancel.is_aborted() {
            return Err(EngineError::Aborted);
        }
        if self.kind == Kind::Run {
            let exec = engine.start(&self.text, &self.options.props, out, err)?;
            let abort = exec.abort_handle();
            let _link = cancel.on_abort(move || abort.abort());
            let result = exec.block_on()?.result()?;
            if self.options.result_only {
                emit_json_result(&result, events)?;
                return Ok(None);
            }
            return Ok(Some(format!("Result: {}", inspect(&result))));
        }
        let mut session = engine.session(&self.options.props, out, err);
        let abort = session.abort_handle();
        let _link = cancel.on_abort(move || abort.abort());
        let live = session.debug_breakpoints();
        *live.lock().unwrap_or_else(|e| e.into_inner()) = self.breaks.clone();
        if events.send(Notice::Attached(live)).is_err() {
            return Err(EngineError::Aborted);
        }
        let (pauses, cancel) = (events.clone(), cancel.clone());
        let mut first = true;
        session.set_debug_handler(Some(Box::new(move |frame: &mut dyn DebugFrame| {
            if cancel.is_aborted() {
                return DebugCommand::Quit;
            }
            if frame.source_id() == DEBUG_RESULT_TAIL {
                return DebugCommand::Continue;
            }
            let pause = Pause::capture(frame, first);
            first = false;
            if pauses.send(Notice::Pause(pause)).is_err() {
                return DebugCommand::Quit;
            }
            match commands.recv() {
                Ok(Control::Resume(cmd)) => cmd,
                _ => DebugCommand::Quit,
            }
        })));
        if !self.options.result_only {
            session.eval_with(&self.text, true)?;
            return Ok(Some("Debug session finished".into()));
        }
        let mut program = session.parse(&self.text)?;
        if matches!(
            program.stmts.last().map(|s| &s.kind),
            Some(StmtKind::Expr { .. })
        ) {
            // A REPL session echoes a final expression as well as an explicit return. An inert
            // final statement makes only an actual return produce a value, even in a nested block.
            let tail = propertee_core::parser::parse("if false then\nend", DEBUG_RESULT_TAIL)?;
            program.stmts.extend(tail.stmts);
        }
        let returned = session.eval_parsed(program, true)?;
        let outcome = Outcome {
            has_explicit_return: returned.is_some(),
            return_value: returned.unwrap_or_else(Value::empty_object),
            globals: session.globals(),
        };
        emit_json_result(&outcome.result()?, events)?;
        Ok(None)
    }

    fn run(mut self, events: SyncSender<Notice>, cancel: AbortHandle, commands: Receiver<Control>) {
        let result = FileModuleResolver::new(&self.root)
            .map_err(|msg| EngineError::Runtime(TeeError::new(msg)))
            .and_then(|resolver| {
                let runner = if self.options.show_shell {
                    SimpleTaskRunner::with_live(ShellOutput {
                        sink: sink(&events, &cancel, "[stderr] "),
                        pending: Vec::new(),
                    })
                } else {
                    SimpleTaskRunner::new()
                };
                let engine = wiring::engine(
                    Arc::new(runner),
                    std::mem::take(&mut self.options.script_args),
                    &self.entry,
                    Arc::new(resolver),
                );
                self.execute(&engine, &events, &cancel, commands)
            });
        let error_location = |e: &TeeError| {
            Location::reported(e.source_id.as_deref().unwrap_or(&self.entry), e.line, e.col)
        };
        let prefix = if self.options.result_only {
            "[stderr] "
        } else {
            ""
        };
        let end = match result {
            Ok(summary) => Notice::End(State::Finished, summary),
            Err(
                EngineError::Aborted
                | EngineError::DebugQuit
                | EngineError::Handled {
                    handler: HandlerOutcome::Stopped,
                    ..
                },
            ) => Notice::End(State::Stopped, Some("Execution stopped".into())),
            Err(EngineError::Syntax(e)) => Notice::End(
                State::Failed(Location::reported(&e.source_id, e.line, e.col)),
                Some(format!("{prefix}{}", e.message)),
            ),
            Err(EngineError::Runtime(e)) => Notice::End(
                State::Failed(error_location(&e)),
                Some(format!("{prefix}{}", e.positioned())),
            ),
            // A handled failure was sent to stderr before the script's handler ran.
            Err(EngineError::Handled { error, handler }) => {
                let diagnostic = if self.options.result_only {
                    emit_json_result(&handler.value(), &events)
                        .err()
                        .map(|e| format!("[stderr] {}", e.positioned()))
                } else {
                    None
                };
                Notice::End(State::Failed(error_location(&error)), diagnostic)
            }
        };
        let _ = events.send(end);
    }
}

enum Control {
    Resume(DebugCommand),
    Breakpoints(BTreeSet<u32>),
}

struct Worker {
    cancel: AbortHandle,
    commands: Sender<Control>,
    external: bool,
    live: Option<Breakpoints>,
    events: Option<Receiver<Notice>>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn stop(&self) {
        self.cancel.abort(); // also wakes sleeps and cancels running native tasks
        let _ = self.commands.send(Control::Resume(DebugCommand::Quit)); // releases a paused handler
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // A full output queue must release its producer before we wait for the thread.
        self.events.take();
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(PartialEq, Eq)]
pub enum Tab {
    Output,
    Variables,
}

pub struct Execution {
    pub kind: Kind,
    pub entry: String,
    pub state: State,
    // A mouse selection can keep this history while the worker appends new lines.
    pub output: Arc<OutputHistory>,
    pub images: OutputImages,
    pub tab: Tab,
    pub focused: bool, // Receives editor-side keys while the result pane has focus.
    pub scroll: usize, // output counts from the bottom, variables from the top
    pub left: usize,
    worker: Option<Worker>,
}

impl Execution {
    pub fn start(
        kind: Kind,
        source: &str,
        path: Option<&Path>,
        breaks: &BTreeSet<u32>,
        options: Options,
        runtime: Option<&Path>,
    ) -> io::Result<Self> {
        let path = path.map(java::absolute_normalized);
        let root = path
            .as_deref()
            .and_then(Path::parent)
            .unwrap_or(Path::new("."))
            .to_owned();
        let entry = path
            .as_deref()
            .map_or_else(|| "<memory>".into(), |p| p.to_string_lossy().into_owned());
        let request = Request {
            kind,
            text: script_source(source).into_owned(),
            options,
            entry: entry.clone(),
            root,
            breaks: breaks.clone(),
        };
        let (tx, rx) = mpsc::sync_channel(128);
        let (commands, replies) = mpsc::channel();
        let cancel = AbortHandle::new();
        let token = cancel.clone();
        let external = runtime.is_some();
        let runtime = runtime.map(Path::to_owned);
        let thread = thread::Builder::new()
            .name("flatcode-run".into())
            .stack_size(stack::stack_size())
            .spawn(move || match runtime {
                Some(program) => external::run(request, &program, tx, token, replies),
                None => request.run(tx, token, replies),
            })?;
        Ok(Self {
            kind,
            entry,
            state: State::Running,
            output: Arc::new(OutputHistory::new(80)),
            images: OutputImages::default(),
            tab: Tab::Output,
            focused: true,
            scroll: 0,
            left: 0,
            worker: Some(Worker {
                external,
                cancel,
                commands,
                events: Some(rx),
                live: None,
                thread: Some(thread),
            }),
        })
    }

    pub fn active(&self) -> bool {
        self.worker.is_some()
    }

    pub fn stop(&mut self) {
        if let Some(w) = &self.worker {
            w.stop();
            self.state = State::Stopping;
            self.show(Tab::Output);
        }
    }

    pub fn resume(&mut self, cmd: DebugCommand) {
        if matches!(self.state, State::Paused(_))
            && self
                .worker
                .as_ref()
                .is_some_and(|w| w.commands.send(Control::Resume(cmd)).is_ok())
        {
            self.state = State::Running;
            self.show(Tab::Output);
        }
    }

    pub fn sync_breakpoints(&self, breaks: &BTreeSet<u32>) {
        let Some(worker) = &self.worker else { return };
        if worker.external {
            let _ = worker.commands.send(Control::Breakpoints(breaks.clone()));
        } else if let Some(live) = &worker.live {
            live.lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone_from(breaks);
        }
    }

    pub fn location(&self) -> Option<&Location> {
        match &self.state {
            State::Paused(p) => Some(&p.at),
            State::Failed(at) => at.as_ref(),
            _ => None,
        }
    }

    pub fn entry_location(&self) -> Option<&Location> {
        self.location().filter(|loc| loc.source == self.entry)
    }

    fn line(&mut self, line: String) {
        let output = Arc::make_mut(&mut self.output);
        let added = output.push(line);
        if self.tab == Tab::Output && self.scroll > 0 {
            self.scroll = (self.scroll + added).min(output.rows - 1);
        }
    }

    pub fn resize_output(&mut self, width: usize) {
        let width = width.max(1);
        if self.output.width != width {
            let offset = if self.tab == Tab::Output {
                self.scroll
            } else {
                0
            };
            let scroll = Arc::make_mut(&mut self.output).reflow(width, offset);
            if self.tab == Tab::Output {
                self.scroll = scroll;
            }
        }
    }

    pub fn show(&mut self, tab: Tab) {
        if tab != self.tab {
            self.images.selected = None;
        }
        self.tab = tab;
        self.scroll = 0;
        self.left = 0;
    }

    pub fn toggle_tab(&mut self) {
        if matches!(self.state, State::Paused(_)) {
            self.show(if self.tab == Tab::Output {
                Tab::Variables
            } else {
                Tab::Output
            });
        }
    }

    pub fn rows(&self) -> usize {
        match (&self.tab, &self.state) {
            (Tab::Variables, State::Paused(p)) => p.inspector.len(),
            _ => self.output.rows,
        }
    }

    pub fn row(&self, index: usize) -> Option<&str> {
        match (&self.tab, &self.state) {
            (Tab::Variables, State::Paused(p)) => p.inspector.get(index).map(String::as_str),
            _ => self
                .output
                .segment(index)
                .map(|(line, span)| &self.output[line][span]),
        }
    }

    pub fn first_row(&self, count: usize) -> usize {
        let last = self.rows().saturating_sub(count);
        match self.tab {
            Tab::Output => last.saturating_sub(self.scroll),
            Tab::Variables => self.scroll.min(last),
        }
    }

    pub fn scroll_rows(&mut self, delta: isize, visible: usize) {
        let last = self.rows().saturating_sub(visible);
        let offset = match self.tab {
            Tab::Output => -delta,
            Tab::Variables => delta,
        };
        self.scroll = self
            .scroll
            .min(last)
            .saturating_add_signed(offset)
            .min(last);
    }

    pub fn pan_right(&mut self, count: usize) {
        let first = self.first_row(count);
        let width = (first..first + count)
            .filter_map(|i| self.row(i))
            .map(display_width)
            .max()
            .unwrap_or(0);
        self.left = (self.left + 8).min(width.saturating_sub(1));
    }

    fn finish(&mut self, state: State, summary: Option<&str>) {
        self.state = state;
        if self.tab != Tab::Output {
            self.show(Tab::Output);
        }
        if let Some(summary) = summary {
            for line in summary.split('\n') {
                self.line(clipped(line));
            }
        }
        self.worker.take();
    }

    // A bounded batch keeps input responsive during an output-heavy run.
    pub fn poll(&mut self, breaks: &BTreeSet<u32>) -> bool {
        let mut changed = false;
        for _ in 0..256 {
            let Some(worker) = &mut self.worker else {
                break;
            };
            match worker
                .events
                .as_ref()
                .expect("live worker has a receiver")
                .try_recv()
            {
                Ok(Notice::Line(line)) => self.line(line),
                Ok(Notice::Attached(live)) => {
                    worker.live = Some(live);
                    self.sync_breakpoints(breaks);
                }
                Ok(Notice::Pause(p)) if !matches!(self.state, State::Stopping) => {
                    self.state = State::Paused(p);
                    self.show(Tab::Variables);
                }
                Ok(Notice::Pause(_)) => {}
                Ok(Notice::End(state, summary)) => self.finish(state, summary.as_deref()),
                Err(TryRecvError::Disconnected) => {
                    self.finish(
                        State::Failed(None),
                        Some("Runtime worker exited unexpectedly"),
                    );
                }
                Err(TryRecvError::Empty) => break,
            }
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_shell_handles_partial_utf8_and_shows_a_long_line_before_its_newline() {
        let (events, received) = mpsc::sync_channel(4);
        let mut shell = ShellOutput {
            sink: sink(&events, &AbortHandle::new(), "[stderr] "),
            pending: Vec::new(),
        };
        let word = "한글\r\n".as_bytes();
        shell.write_all(&word[..1]).unwrap();
        assert!(received.try_recv().is_err());
        shell.write_all(&word[1..]).unwrap();
        assert!(matches!(received.try_recv(), Ok(Notice::Line(s)) if s == "[stderr] 한글"));
        shell.write_all(&vec![b'x'; LINE_BYTES * 2]).unwrap();
        assert!(
            matches!(received.try_recv(), Ok(Notice::Line(s)) if s.ends_with('…') && s.len() == LINE_BYTES + "[stderr] ".len())
        );
        shell.write_all(b"more\nnext\n").unwrap();
        assert!(matches!(received.try_recv(), Ok(Notice::Line(s)) if s == "[stderr] next"));
        assert!(received.try_recv().is_err());
    }
}
