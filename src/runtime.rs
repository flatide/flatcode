use crate::file::temporary_file;
use crate::language::script_source;
use rustix::process::{kill_process_group, Pid, Signal};
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub enum Selection {
    Auto,
    Bundled,
    Program(PathBuf),
}

impl Selection {
    pub fn resolve(self) -> Option<PathBuf> {
        match self {
            Self::Bundled => None,
            Self::Program(path) => Some(path),
            Self::Auto => env::var_os("FLATCODE_RUNTIME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    env::split_paths(&env::var_os("PATH")?)
                        .map(|dir| dir.join("propertee2"))
                        .find(|path| {
                            path.is_file()
                                && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
                        })
                        .and_then(|path| std::path::absolute(path).ok())
                }),
        }
    }
}

pub struct Temporary(pub PathBuf);

impl Temporary {
    fn create() -> io::Result<(Self, File)> {
        let (path, file) = temporary_file(&env::temp_dir().canonicalize()?, true)?;
        Ok((Self(path), file))
    }

    pub fn snapshot(text: &str) -> io::Result<Self> {
        let (snapshot, mut file) = Self::create()?;
        file.write_all(text.as_bytes())?;
        Ok(snapshot)
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn lists_option(help: &str, option: &str) -> bool {
    help.lines()
        .any(|line| line.split_whitespace().next() == Some(option))
}

// Probe without passing the script. Retrying a run to discover its options could
// repeat file writes or shell commands.
pub fn supports_show_result(runtime: &Path, cancelled: impl Fn() -> bool) -> io::Result<bool> {
    let (capture, file) = Temporary::create()?;
    let mut child = Command::new(runtime)
        .process_group(0)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(file)
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Ok(false);
            }
            let mut bytes = Vec::new();
            File::open(&capture.0)?
                .take(65536)
                .read_to_end(&mut bytes)?;
            return Ok(lists_option(
                &String::from_utf8_lossy(&bytes),
                "--show-result",
            ));
        }
        if cancelled() || Instant::now() >= deadline {
            let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
            child.wait()?;
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub enum CheckResult {
    Builtin,
    Passed,
    Diagnostic(String, Option<(u32, u32)>),
}

pub struct SyntaxCheck {
    runtime: PathBuf,
    root: PathBuf,
    snapshot: Temporary,
    capture: Temporary,
    child: Child,
    probing: bool,
    pub revision: u64,
    pub path: PathBuf,
}

impl SyntaxCheck {
    pub fn start(runtime: &Path, path: &Path, text: &str, revision: u64) -> io::Result<Self> {
        let root = std::path::absolute(path)?
            .parent()
            .unwrap_or(Path::new("."))
            .to_owned();
        let snapshot = Temporary::snapshot(&script_source(text))?;
        let (capture, file) = Temporary::create()?;
        let child = Command::new(runtime)
            .process_group(0)
            .arg("--help")
            .stdin(Stdio::null())
            .stdout(file)
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            runtime: runtime.to_owned(),
            root,
            snapshot,
            capture,
            child,
            probing: true,
            revision,
            path: path.to_owned(),
        })
    }

    pub fn poll(&mut self) -> io::Result<Option<CheckResult>> {
        let Some(status) = self.child.try_wait()? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        File::open(&self.capture.0)?
            .take(65536)
            .read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        if self.probing {
            if !status.success() {
                return Err(io::Error::other(format!(
                    "runtime --help failed ({status})"
                )));
            }
            if !lists_option(&text, "--check") {
                return Ok(Some(CheckResult::Builtin));
            }
            let file = File::create(&self.capture.0)?;
            self.child = Command::new(&self.runtime)
                .process_group(0)
                .arg("--check")
                .arg("--module-root")
                .arg(&self.root)
                .arg(&self.snapshot.0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(file)
                .spawn()?;
            self.probing = false;
            return Ok(None);
        }
        if status.success() {
            return Ok(Some(CheckResult::Passed));
        }
        let entry = self.path.to_string_lossy();
        let message = text
            .trim()
            .replace(self.snapshot.0.to_string_lossy().as_ref(), &entry);
        let at = diagnostic_position(&message, &entry);
        let message = if message.is_empty() {
            format!("runtime --check failed ({status})")
        } else {
            message
        };
        Ok(Some(CheckResult::Diagnostic(message, at)))
    }
}

impl Drop for SyntaxCheck {
    fn drop(&mut self) {
        // Repeated checks, closing a tab and quitting all release the checker and its files.
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = kill_process_group(Pid::from_child(&self.child), Signal::KILL);
            let _ = self.child.wait();
        }
    }
}

pub fn diagnostic_position(message: &str, entry: &str) -> Option<(u32, u32)> {
    let position = if let Some(error) = message.strip_prefix("Runtime error: Runtime Error at ") {
        let error = error
            .strip_prefix("line ")
            .or_else(|| error.strip_prefix(entry)?.strip_prefix(" line "))?;
        error.split_once(": ")?.0
    } else {
        let error = message
            .strip_prefix("propertee2: ")?
            .strip_prefix(entry)?
            .strip_prefix(": ")?;
        error
            .strip_prefix("syntax error at ")
            .or_else(|| error.strip_prefix("load error at "))?
            .split_once(" - ")?
            .0
    };
    let (line, column) = position.split_once(':')?;
    Some((
        line.parse().ok()?,
        column.parse::<u32>().ok()?.saturating_sub(1),
    ))
}
