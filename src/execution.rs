use crate::buffer::display_width;
use crate::image_viewer::OutputImages;
use crate::language::{script_source, Language};
use crate::resolver::FileModuleResolver;
use propertee_cli::{args::Options, imports, stack};
use propertee_core::ast::StmtKind;
use propertee_core::coop::AbortHandle;
use propertee_core::interp::{BreakReason, Breakpoints, DebugCommand, DebugFrame, EvalError, Sink};
#[cfg(unix)]
use propertee_core::task::SimpleTaskRunner;
use propertee_core::value::format;
use propertee_core::{Engine, EngineError, HandlerOutcome, Outcome, Session, TeeError, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

mod dap;
mod external;
mod final_frame;
mod output;
mod progress;
#[cfg(any(windows, test))]
mod windows_shell;
pub use output::OutputHistory;

const OUTPUT_LINES: usize = 1000;
const LINE_BYTES: usize = 8192;
const EVAL_HISTORY: usize = 50;
const DEBUG_RESULT_TAIL: &str = "<flatcode-result>";
pub(crate) const MEMORY_ENTRY: &str = "<memory>";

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

pub fn pane_height(body: usize, preferred: Option<usize>) -> usize {
    let maximum = body.saturating_sub(1);
    preferred
        .unwrap_or_else(|| (body / 2).clamp(3, 12))
        .clamp(2.min(maximum), maximum)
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
    pub inspector: Arc<[String]>,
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
            inspector: inspector.into(),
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

// None identifies the entry buffer, including an untitled one. Module IDs are real file paths.
pub type SourceBreakpoints = BTreeMap<Option<String>, BTreeSet<u32>>;
type LiveBreakpoints = BTreeMap<Option<String>, Breakpoints>;

enum Notice {
    Line(String),
    Attached(LiveBreakpoints),
    Pause(Pause),
    Ready,
    Inspected(Arc<[String]>),
    Evaluated(Result<String, String>, Arc<[String]>),
    Unwinding,
    End(State, Option<String>),
}

fn echo(value: Option<Value>) -> Result<String, String> {
    match value {
        Some(value) => format::display(&value).map_err(|e| e.positioned()),
        None => Ok(String::new()),
    }
}

fn paused_commands(
    frame: &mut dyn DebugFrame,
    commands: &Receiver<Control>,
    events: &SyncSender<Notice>,
) -> DebugCommand {
    while let Ok(control) = commands.recv() {
        match control {
            Control::Evaluate(source) => {
                let result = match frame.eval(&source) {
                    Ok(value) => echo(value),
                    Err(EvalError::Syntax(e)) => Err(e.message),
                    Err(EvalError::Runtime(e)) => Err(e.positioned()),
                };
                // A snippet can stop just this thread. The script may break again.
                if frame.unwinding() {
                    let _ = events.send(Notice::Unwinding);
                    return DebugCommand::Continue;
                }
                let inspector = Pause::capture(frame, false).inspector;
                if events.send(Notice::Evaluated(result, inspector)).is_err() {
                    break;
                }
            }
            Control::Resume(cmd) => return cmd,
            Control::Inspect | Control::Breakpoints(..) => {}
        }
    }
    DebugCommand::Quit
}

// The original interpreter owns the globals, functions and imported modules.
// Wait for input without polling or running any of the script a second time.
fn finished_commands(
    session: &mut Session,
    commands: &Receiver<Control>,
    events: &SyncSender<Notice>,
    cancel: &AbortHandle,
) -> Result<(), EngineError> {
    fn globals(session: &Session) -> Arc<[String]> {
        let vars = session.globals();
        let mut lines = vec![format!("Globals ({})", vars.len())];
        lines.extend(
            vars.iter()
                .map(|(name, value)| format!("  {name} = {}", inspect(value))),
        );
        lines.into()
    }
    events
        .send(Notice::Ready)
        .map_err(|_| EngineError::Aborted)?;
    while let Ok(control) = commands.recv() {
        let reply = match control {
            Control::Inspect => Notice::Inspected(globals(session)),
            Control::Evaluate(source) => {
                let result = session
                    .eval(&source)
                    .map_err(|e| e.to_string())
                    .and_then(echo);
                Notice::Evaluated(result, globals(session))
            }
            Control::Resume(_) => break,
            Control::Breakpoints(..) => continue,
        };
        if cancel.is_aborted() || events.send(reply).is_err() {
            return Err(EngineError::Aborted);
        }
    }
    Ok(())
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
    progress: Arc<progress::Progress>,
    language: Language,
    kind: Kind,
    text: String,
    options: Options,
    entry: String,
    root: PathBuf,
    breaks: SourceBreakpoints,
}

impl Request {
    fn execute(
        &self,
        engine: &Engine,
        resolver: &FileModuleResolver,
        events: &SyncSender<Notice>,
        cancel: &AbortHandle,
        commands: Receiver<Control>,
    ) -> Result<(), EngineError> {
        let out: Sink = if self.options.result_only {
            Box::new(|_| {})
        } else {
            sink(events, cancel, "")
        };
        let err = sink(events, cancel, "[stderr] ");
        if cancel.is_aborted() {
            return Err(EngineError::Aborted);
        }
        let mut session = engine.session(&self.options.props, out, err);
        let abort = session.abort_handle();
        let _link = cancel.on_abort(move || abort.abort());
        let mut program = session.parse(&self.text)?;
        let debug = self.kind == Kind::Debug;
        let commands = Arc::new(Mutex::new(commands));
        if debug {
            let commands = commands.clone();
            let mut live = LiveBreakpoints::from([(None, session.debug_breakpoints())]);
            // A module imported only by another module may get its first
            // breakpoint after the entry pause, when its tab is opened.
            for module in imports::reached(&program.imports, resolver) {
                let lines = session.debug_breakpoints_for(&module.source_id);
                live.insert(Some(module.source_id), lines);
            }
            for (source, lines) in &self.breaks {
                if let Some(target) = live.get(source) {
                    target
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone_from(lines);
                }
            }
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
                paused_commands(frame, &commands.lock().unwrap(), &pauses)
            })));
        }
        if matches!(
            program.stmts.last().map(|s| &s.kind),
            Some(StmtKind::Expr { .. })
        ) {
            // A REPL session echoes a final expression as well as an explicit return. An inert
            // final statement makes only an actual return produce a value, even in a nested block.
            let tail = propertee_core::parser::parse("if false then\nend", DEBUG_RESULT_TAIL)?;
            program.stmts.extend(tail.stmts);
        }
        let returned = session.eval_parsed(program, debug)?;
        session.set_debug_handler(None);
        if debug && !self.options.result_only {
            let _ = events.send(Notice::Line("Debug session finished".into()));
        } else {
            let outcome = Outcome {
                has_explicit_return: returned.is_some(),
                return_value: returned.unwrap_or_else(Value::empty_object),
                globals: session.globals(),
            };
            let result = outcome.result()?;
            if self.options.result_only {
                emit_json_result(&result, events)?;
            } else {
                let _ = events.send(Notice::Line(format!("Result: {}", inspect(&result))));
            }
        }

        let commands = commands.lock().unwrap();
        finished_commands(&mut session, &commands, events, cancel)
    }

    fn run(mut self, events: SyncSender<Notice>, cancel: AbortHandle, commands: Receiver<Control>) {
        let result = FileModuleResolver::new(&self.root)
            .map_err(|msg| EngineError::Runtime(TeeError::new(msg)))
            .and_then(|resolver| {
                #[cfg(unix)]
                let runner = if self.options.show_shell {
                    SimpleTaskRunner::with_live(ShellOutput {
                        sink: sink(&events, &cancel, "[stderr] "),
                        pending: Vec::new(),
                    })
                } else {
                    SimpleTaskRunner::new()
                };
                let resolver = Arc::new(resolver);
                let args = std::mem::take(&mut self.options.script_args);
                #[cfg(unix)]
                let mut engine = propertee_cli::wiring::engine(
                    Arc::new(runner),
                    args,
                    &self.entry,
                    resolver.clone(),
                );
                // The CLI's wiring accepts only its Unix module resolver and /bin/sh runner.
                #[cfg(windows)]
                let mut engine = {
                    let mut engine = Engine::new();
                    let live = self
                        .options
                        .show_shell
                        .then(|| (events.clone(), cancel.clone()));
                    engine
                        .set_platform(Arc::new(propertee_core::host::DefaultPlatform::new()))
                        .set_task_runner(Arc::new(windows_shell::Runner::new(live)))
                        .set_args(args)
                        .set_source_id(&self.entry)
                        .set_module_resolver(Some(resolver.clone()))
                        .set_stack_size(stack::stack_size());
                    engine
                };
                engine.set_thread_observer(Some(self.progress.clone()));
                self.execute(&engine, &resolver, &events, &cancel, commands)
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
            Ok(()) => Notice::End(State::Finished, None),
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
    Inspect,
    Resume(DebugCommand),
    Evaluate(String),
    Breakpoints(Option<String>, BTreeSet<u32>),
}

struct Worker {
    cancel: AbortHandle,
    commands: Sender<Control>,
    external: bool,
    live: Option<LiveBreakpoints>,
    pending_breaks: SourceBreakpoints,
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DebugPane {
    Output,
    Variables,
}

pub struct Execution {
    pub kind: Kind,
    pub entry: String,
    pub state: State,
    // A mouse selection can keep this history while the worker appends new lines.
    pub output: Arc<OutputHistory>,
    reports: Arc<progress::Progress>,
    pub progress: progress::Snapshot,
    progress_scroll: usize,
    pub images: OutputImages,
    pub pane: DebugPane,
    pub focused: bool, // Receives editor-side keys while the result pane has focus.
    pub output_scroll: usize, // rows above the live tail
    pub variables_scroll: usize,
    pub variables_left: usize,
    final_variables: Option<Arc<[String]>>,
    inspecting: bool,
    pub evaluating: bool,
    pub eval_history: Vec<String>,
    worker: Option<Worker>,
}

impl Execution {
    pub fn start(
        language: Language,
        kind: Kind,
        source: &str,
        path: Option<&Path>,
        breaks: SourceBreakpoints,
        options: Options,
        runtime: Option<&Path>,
    ) -> io::Result<Self> {
        #[cfg(unix)]
        let path = path.map(propertee_cli::java::absolute_normalized);
        #[cfg(windows)]
        let path = path.map(crate::file::path_key);
        let root = match path.as_deref().and_then(Path::parent) {
            Some(parent) => parent.to_owned(),
            None if language.is_script() => std::env::current_dir()?,
            None => PathBuf::from("."),
        };
        let entry = path
            .as_deref()
            .map_or_else(|| MEMORY_ENTRY.into(), |p| p.to_string_lossy().into_owned());
        let reports = Arc::new(progress::Progress::default());
        let request = Request {
            progress: reports.clone(),
            language,
            kind,
            text: match language {
                Language::Python => source.to_owned(),
                Language::Bash | Language::Csh | Language::Tcsh => {
                    source.replace("\r\n", "\n").replace('\r', "\n")
                }
                _ => script_source(source).into_owned(),
            },
            options,
            entry: entry.clone(),
            root,
            breaks,
        };
        let (tx, rx) = mpsc::sync_channel(128);
        let (commands, replies) = mpsc::channel();
        let cancel = AbortHandle::new();
        let token = cancel.clone();
        let runtime = if language.is_script() {
            Some(PathBuf::from(language.interpreter()))
        } else {
            runtime.map(Path::to_owned)
        };
        let external = runtime.is_some();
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
            reports,
            progress: progress::Snapshot::default(),
            progress_scroll: 0,
            images: OutputImages::default(),
            pane: DebugPane::Output,
            focused: true,
            output_scroll: 0,
            variables_scroll: 0,
            variables_left: 0,
            final_variables: None,
            inspecting: false,
            evaluating: false,
            eval_history: Vec::new(),
            worker: Some(Worker {
                external,
                cancel,
                commands,
                events: Some(rx),
                live: None,
                pending_breaks: SourceBreakpoints::new(),
                thread: Some(thread),
            }),
        })
    }

    pub fn active(&self) -> bool {
        self.worker.is_some() && !matches!(self.state, State::Finished)
    }

    pub fn can_edit_source(&self) -> bool {
        // A run uses the launch snapshot. A live debugger still needs matching
        // source positions for its breakpoints and step commands.
        self.kind == Kind::Run || !self.active()
    }

    pub fn can_evaluate(&self) -> bool {
        matches!(self.state, State::Paused(_))
            || (matches!(self.state, State::Finished) && self.worker.is_some())
    }

    pub fn has_variables_pane(&self) -> bool {
        self.kind == Kind::Debug && self.active() || self.can_evaluate()
    }

    pub fn needs_poll(&self) -> bool {
        self.active() || self.evaluating || self.inspecting
    }

    pub fn show_variables(&mut self) {
        self.pane = DebugPane::Variables;
        // Asking the adapter for every value can materialize lazy FILE_LINES.
        // A normal run shouldn't do that until the user requests Variables.
        if matches!(self.state, State::Finished)
            && !self.inspecting
            && self.final_variables.is_none()
        {
            self.inspecting = self
                .worker
                .as_ref()
                .is_some_and(|w| w.commands.send(Control::Inspect).is_ok());
        }
    }

    pub fn stop(&mut self) {
        if let Some(w) = self
            .worker
            .as_ref()
            .filter(|_| self.active() || self.evaluating)
        {
            w.stop();
            self.final_variables = None;
            self.state = State::Stopping;
            self.pane = DebugPane::Output;
        }
    }

    pub fn resume(&mut self, cmd: DebugCommand) {
        if !self.evaluating
            && matches!(self.state, State::Paused(_))
            && self
                .worker
                .as_ref()
                .is_some_and(|w| w.commands.send(Control::Resume(cmd)).is_ok())
        {
            self.state = State::Running;
            self.pane = DebugPane::Output;
        }
    }

    pub fn evaluate(&mut self, source: &str) -> bool {
        let source = source.trim();
        if source.is_empty() || self.evaluating || !self.can_evaluate() {
            return false;
        }
        let Some(worker) = &self.worker else {
            return false;
        };
        if worker
            .commands
            .send(Control::Evaluate(source.into()))
            .is_err()
        {
            return false;
        }
        self.evaluating = true;
        self.output_scroll = 0;
        self.line(format!("> {}", clipped(source)));
        if self.eval_history.last().is_none_or(|last| last != source) {
            if self.eval_history.len() == EVAL_HISTORY {
                self.eval_history.remove(0);
            }
            self.eval_history.push(source.into());
        }
        true
    }

    pub fn sync_breakpoints(&mut self, source: Option<String>, lines: &BTreeSet<u32>) {
        let Some(worker) = &mut self.worker else {
            return;
        };
        if self.kind != Kind::Debug || matches!(self.state, State::Finished) {
            return;
        }
        if worker.external {
            let _ = worker
                .commands
                .send(Control::Breakpoints(source, lines.clone()));
        } else if let Some(live) = &worker.live {
            if let Some(target) = live.get(&source) {
                target
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone_from(lines);
            }
        } else {
            worker.pending_breaks.insert(source, lines.clone());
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
        if self.output_scroll > 0 {
            self.output_scroll = (self.output_scroll + added).min(output.rows - 1);
        }
    }

    pub fn resize_output(&mut self, width: usize) {
        let width = width.max(1);
        if self.output.width != width {
            self.output_scroll = Arc::make_mut(&mut self.output).reflow(width, self.output_scroll);
        }
    }

    pub fn inspector(&self) -> Option<&Arc<[String]>> {
        match &self.state {
            State::Paused(pause) => Some(&pause.inspector),
            _ => self.final_variables.as_ref(),
        }
    }

    pub fn variables(&self) -> &[String] {
        self.inspector().map_or(&[], |lines| lines.as_ref())
    }

    pub fn first_row(&self, pane: DebugPane, visible: usize) -> usize {
        match pane {
            DebugPane::Output => self
                .output
                .rows
                .saturating_sub(visible)
                .saturating_sub(self.output_scroll),
            DebugPane::Variables => self
                .variables_scroll
                .min(self.variables().len().saturating_sub(visible)),
        }
    }

    pub fn scroll_rows(&mut self, pane: DebugPane, delta: isize, visible: usize) {
        let (last, offset, direction) = match pane {
            DebugPane::Output => (
                self.output.rows.saturating_sub(visible),
                &mut self.output_scroll,
                -delta,
            ),
            DebugPane::Variables => (
                self.variables().len().saturating_sub(visible),
                &mut self.variables_scroll,
                delta,
            ),
        };
        *offset = (*offset)
            .min(last)
            .saturating_add_signed(direction)
            .min(last);
    }

    pub fn pan_right(&mut self, count: usize) {
        let first = self.first_row(DebugPane::Variables, count);
        let width = self
            .variables()
            .iter()
            .skip(first)
            .take(count)
            .map(|s| display_width(s))
            .max()
            .unwrap_or(0);
        self.variables_left = (self.variables_left + 8).min(width.saturating_sub(1));
    }

    fn finish(&mut self, state: State, summary: Option<&str>) {
        self.evaluating = false;
        self.inspecting = false;
        self.final_variables = None;
        self.state = state;
        self.pane = DebugPane::Output;
        if let Some(summary) = summary {
            for line in summary.split('\n') {
                self.line(clipped(line));
            }
        }
        self.worker.take();
        self.reports.finish();
    }

    // A bounded batch keeps input responsive during an output-heavy run.
    pub fn poll(&mut self) -> bool {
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
                    for (source, lines) in std::mem::take(&mut worker.pending_breaks) {
                        self.sync_breakpoints(source, &lines);
                    }
                }
                Ok(Notice::Pause(p)) if !matches!(self.state, State::Stopping) => {
                    self.state = State::Paused(p);
                    self.pane = DebugPane::Variables;
                    self.variables_scroll = 0;
                    self.variables_left = 0;
                }
                Ok(Notice::Pause(_)) => {}
                Ok(Notice::Ready) => {
                    // An adapter held at the final frame won't send progressEnd for main.
                    self.reports.finish();
                    if !matches!(self.state, State::Stopping) {
                        self.state = State::Finished;
                        self.pane = DebugPane::Output;
                        self.variables_scroll = 0;
                        self.variables_left = 0;
                    }
                }
                Ok(Notice::Inspected(inspector)) => {
                    self.inspecting = false;
                    if matches!(self.state, State::Finished) {
                        self.final_variables = Some(inspector);
                    }
                }
                Ok(Notice::Unwinding) => {
                    self.evaluating = false;
                    if matches!(self.state, State::Paused(_)) {
                        self.state = State::Running;
                        self.pane = DebugPane::Output;
                    }
                    // Let the editor leave this frame before following a new stop.
                    return true;
                }
                Ok(Notice::Evaluated(result, inspector)) => {
                    self.evaluating = false;
                    if let State::Paused(pause) = &mut self.state {
                        pause.inspector = inspector;
                    } else if matches!(self.state, State::Finished) {
                        self.final_variables = Some(inspector);
                    }
                    let reply = match result {
                        Ok(value) if value.is_empty() => "=> OK".into(),
                        Ok(value) => format!("=> {}", clipped(&value)),
                        Err(message) => format!("Eval error: {}", clipped(&message)),
                    };
                    for line in reply.lines() {
                        self.line(line.into());
                    }
                }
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
        if let Some(progress) = self.reports.snapshot() {
            self.progress = progress;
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
