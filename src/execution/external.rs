//! Run the current buffer in an isolated runtime process; only stdin/stdout carry DAP.
use super::final_frame::FinalFrame;
use super::{
    dap, AbortHandle, Control, Kind, Location, Notice, Request, State, LINE_BYTES, MEMORY_ENTRY,
};
use crate::language::Language;
use crate::process::Process;
use crate::runtime::{diagnostic_location, runtime_options, Temporary};
use propertee_core::value::{format, Value};
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::Mutex;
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
    pub(super) fn is_program(&self, path: &str) -> bool {
        #[cfg(windows)]
        {
            // debugpy and the shell can change the drive case or separator.
            let normalize = |s: &str| s.strip_prefix(r"\\?\").unwrap_or(s).replace('/', r"\");
            normalize(path).eq_ignore_ascii_case(&normalize(self.program))
        }
        #[cfg(unix)]
        {
            path == self.program
        }
    }

    pub fn line(&self, line: &str, stderr: bool) -> io::Result<()> {
        let prefix = if stderr { "[stderr] " } else { "" };
        let mut line = format!("{prefix}{}", line.trim_end_matches('\r'));
        if let Some(mut at) = diagnostic_location(&line, self.entry) {
            // A snapshot is temporary. Its diagnostic always refers to the entry buffer.
            if self.is_program(&at.source) {
                line = line.replacen(&at.source, self.entry, 1);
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
    if request.language.is_script() {
        return script(request, runtime, events, cancel, commands);
    }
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
    drive(cmd, output, request, cancel, commands)
}

// Keep unsaved scripts out of a shared module search path. The owner is
// Flatcode, so cancelling an adapter also removes its private working files.
struct ScriptDirectory(PathBuf);

impl ScriptDirectory {
    fn create() -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = crate::file::path_key(&std::env::temp_dir());
        loop {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("flatcode-script-{}-{seq}", std::process::id()));
            #[cfg(unix)]
            let result = fs::DirBuilder::new().mode(0o700).create(&path);
            #[cfg(windows)]
            let result = fs::create_dir(&path);
            match result {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn program(&self, request: &Request) -> io::Result<PathBuf> {
        // An untitled buffer has no backing file, even if its display name exists on disk.
        let path = if request.entry == MEMORY_ENTRY {
            self.0
                .join("untitled")
                .with_extension(request.language.extension())
        } else {
            let entry = Path::new(&request.entry);
            // Preserve __file__ / $0 only if the on-disk contents still match.
            if fs::read(entry).is_ok_and(|s| s == request.text.as_bytes()) {
                return Ok(entry.to_owned());
            }
            self.0.join(
                entry
                    .file_name()
                    .ok_or_else(|| io::Error::other("missing filename"))?,
            )
        };
        fs::write(&path, &request.text)?;
        Ok(path)
    }
}

impl Drop for ScriptDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn script(
    request: &Request,
    runtime: &Path,
    events: &SyncSender<Notice>,
    cancel: &AbortHandle,
    commands: Receiver<Control>,
) -> io::Result<(i32, Option<Location>)> {
    let directory = ScriptDirectory::create()?;
    let path = directory.program(request)?;
    let program = path
        .to_str()
        .ok_or_else(|| io::Error::other("non-UTF-8 script path"))?;
    let output = Output {
        events,
        program,
        entry: &request.entry,
        diagnostic: Mutex::default(),
        final_frame: None,
        dap_show_result: false,
    };
    let command = if request.kind == Kind::Debug {
        let mut adapter = dap::adapter(request.language, runtime, &directory.0)?;
        adapter.stdin(Stdio::piped());
        adapter
    } else {
        let mut interpreter = Command::new(runtime);
        interpreter.current_dir(&request.root).stdin(Stdio::null());
        if request.language == Language::Python {
            interpreter.arg("-u");
            if program != request.entry {
                // An unsaved program lives outside its import root.
                interpreter.env("PYTHONPATH", python_path(&request.root)?);
            }
        } else if request.language == Language::Bash {
            // Bash -f would disable filename expansion.
            interpreter
                .args(["--noprofile", "--norc"])
                .env_remove("BASH_ENV");
        } else {
            interpreter.arg("-f");
        }
        #[cfg(windows)]
        let program = if request.language == Language::Python {
            program.to_owned()
        } else {
            program.replace('\\', "/")
        };
        interpreter.arg(program).args(&request.options.script_args);
        interpreter
    };
    drive(command, output, request, cancel, commands)
}

pub(super) fn python_path(root: &Path) -> io::Result<std::ffi::OsString> {
    let existing = std::env::var_os("PYTHONPATH");
    let paths = existing.iter().flat_map(std::env::split_paths);
    std::env::join_paths(std::iter::once(root.to_owned()).chain(paths)).map_err(io::Error::other)
}

fn drive(
    mut cmd: Command,
    output: Output<'_>,
    request: &Request,
    cancel: &AbortHandle,
    commands: Receiver<Control>,
) -> io::Result<(i32, Option<Location>)> {
    if cancel.is_aborted() {
        return Err(io::Error::other("cancelled"));
    }
    #[cfg(windows)]
    if request.language == Language::Python {
        // Redirected Python output otherwise uses the Windows ANSI code page.
        cmd.env("PYTHONIOENCODING", "utf-8");
    }
    let mut process =
        Process::spawn(cmd.stdout(Stdio::piped()).stderr(Stdio::piped())).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{}: {error}", cmd.get_program().to_string_lossy()),
            )
        })?;
    let kill = process.killer();
    let child = &mut process.child;
    let use_dap = child.stdin.is_some();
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
    let status = loop {
        if let Some(status) = process.try_wait()? {
            break status;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let code = result?.unwrap_or_else(|| status.code().unwrap_or(1));
    Ok((code, output.diagnostic.into_inner().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untitled_scripts_use_private_snapshots_with_the_selected_extension() {
        for (language, name) in [
            (Language::Python, "untitled.py"),
            (Language::Bash, "untitled.sh"),
            (Language::Tcsh, "untitled.tcsh"),
            (Language::Csh, "untitled.csh"),
        ] {
            let request = Request {
                language,
                kind: Kind::Debug,
                text: "# unsaved\n".into(),
                entry: MEMORY_ENTRY.into(),
                root: std::env::current_dir().unwrap(),
                progress: Default::default(),
                options: Default::default(),
                breaks: Default::default(),
            };
            let directory = ScriptDirectory::create().unwrap();
            let path = directory.program(&request).unwrap();
            assert_eq!(path, directory.0.join(name));
            assert_eq!(fs::read_to_string(&path).unwrap(), request.text);
            drop(directory);
            assert!(!path.exists());
        }
    }
}
