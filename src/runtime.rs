use crate::execution::Location;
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

#[derive(Default)]
pub struct RuntimeOptions {
    pub show_result: bool,
    pub dap: bool,
    pub dap_show_shell: bool,
    pub dap_show_result: bool,
}

impl RuntimeOptions {
    fn from_help(help: &str) -> Self {
        let mut options = Self {
            show_result: lists_option(help, "--show-result"),
            ..Self::default()
        };
        // Older builds list both flags for the CLI but silently ignore them
        // under --dap. Only count flags in the adapter's own help paragraph.
        let mut lines = help.lines();
        if let Some(header) = lines.find(|line| line.split_whitespace().next() == Some("--dap")) {
            options.dap = true;
            let indent = |line: &str| line.len() - line.trim_start().len();
            let details =
                lines.take_while(|line| !line.trim().is_empty() && indent(line) > indent(header));
            for line in std::iter::once(header).chain(details) {
                options.dap_show_shell |= line.contains("--show-shell");
                options.dap_show_result |= line.contains("--show-result");
            }
        }
        options
    }
}

// Probe without passing the script. Retrying a run to discover its options could
// repeat file writes or shell commands.
pub fn runtime_options(runtime: &Path, cancelled: impl Fn() -> bool) -> io::Result<RuntimeOptions> {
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
                return Ok(RuntimeOptions::default());
            }
            let mut bytes = Vec::new();
            File::open(&capture.0)?
                .take(65536)
                .read_to_end(&mut bytes)?;
            return Ok(RuntimeOptions::from_help(&String::from_utf8_lossy(&bytes)));
        }
        if cancelled() || Instant::now() >= deadline {
            let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
            child.wait()?;
            return Ok(RuntimeOptions::default());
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
        let at = diagnostic_location(&message, &entry)
            .filter(|at| at.source == entry)
            .map(|at| (at.line, at.column));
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

// Both the bundled engine and the CLI report one-based character columns.
// The CLI adds a prefix, and imported modules carry their own source path.
pub fn diagnostic_location(message: &str, entry: &str) -> Option<Location> {
    fn location(source: &str, position: &str) -> Option<Location> {
        let (line, column) = position.split_once(':')?;
        let line = line.parse().ok()?;
        let column = column.parse::<u32>().ok()?.checked_sub(1)?;
        (line > 0 && !source.is_empty()).then(|| Location {
            source: source.to_owned(),
            line,
            column,
        })
    }

    let message = message.strip_prefix("[stderr] ").unwrap_or(message);
    let message = [
        "Runtime error: ",
        "[HANDLER ERROR] ",
        "[THREAD ERROR] ",
        "[MONITOR ERROR] ",
    ]
    .into_iter()
    .find_map(|prefix| message.strip_prefix(prefix))
    .unwrap_or(message);
    if let Some(error) = message.strip_prefix("Runtime Error at ") {
        if let Some(rest) = error.strip_prefix("line ") {
            return location(entry, rest.split_once(": ")?.0);
        }
        // A directory name can itself contain " line " or a colon.
        return error.match_indices(" line ").find_map(|(i, sep)| {
            let position = error[i + sep.len()..].split_once(": ")?.0;
            location(&error[..i], position)
        });
    }
    let (source, position) = if let Some(named) = message.strip_prefix("propertee2: ") {
        named
            .split_once(": syntax error at ")
            .or_else(|| named.split_once(": load error at "))?
    } else {
        let position = message
            .strip_prefix("syntax error at ")
            .or_else(|| message.strip_prefix("load error at "))?;
        (entry, position)
    };
    location(source, position.split_once(" - ")?.0)
}

#[cfg(test)]
mod tests {
    use super::RuntimeOptions;

    #[test]
    fn dap_flags_are_detected_independently_of_script_options() {
        let cli = "  --show-result  print result\n  --show-shell   stream shell output\n";
        let dap = "  --dap          Debug Adapter Protocol server\n                 accepts launch requests\n";
        let old = RuntimeOptions::from_help(&format!("{dap}{cli}"));
        assert!(old.show_result && old.dap);
        assert!(!old.dap_show_shell && !old.dap_show_result);

        let current = RuntimeOptions::from_help(&format!(
            "{cli}{dap}                 --show-shell and --show-result apply to that script\n  --help  usage"
        ));
        assert!(current.dap_show_shell && current.dap_show_result);
        let shell_only = RuntimeOptions::from_help("  --dap  accepts --show-shell\n");
        assert!(shell_only.dap_show_shell && !shell_only.dap_show_result);
    }
}
