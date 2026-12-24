mod checks;
pub mod formatter;

pub use checks::{CheckResult, SyntaxCheck};

use crate::execution::{Location, MEMORY_ENTRY};
use crate::file::temporary_file;
use crate::process::Process;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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
                    let filename = format!("propertee2{}", env::consts::EXE_SUFFIX);
                    env::split_paths(&env::var_os("PATH")?)
                        .map(|dir| dir.join(&filename))
                        .find(|path| {
                            #[cfg(unix)]
                            if rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_err() {
                                return false;
                            }
                            path.is_file()
                        })
                        .and_then(|path| std::path::absolute(path).ok())
                }),
        }
    }
}

pub struct Temporary(pub PathBuf);

impl Temporary {
    fn create() -> io::Result<(Self, File)> {
        let (path, file) = temporary_file(&crate::file::path_key(&env::temp_dir()), true)?;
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
    pub lsp: bool,
    pub show_result: bool,
    pub dap: bool,
    pub dap_show_shell: bool,
    pub dap_show_result: bool,
}

impl RuntimeOptions {
    fn from_help(help: &str) -> Self {
        let mut options = Self {
            lsp: lists_option(help, "--lsp"),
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
    let mut child = Process::spawn(
        Command::new(runtime)
            .arg("--help")
            .stdin(Stdio::null())
            .stdout(file)
            .stderr(Stdio::null()),
    )?;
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
            return Ok(RuntimeOptions::default());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn bash_diagnostic(message: &str) -> Option<(&str, u32, &str)> {
    let (source, tail) = message.rsplit_once(": line ")?;
    let (number, detail) = tail.split_once(": ")?;
    let line = number.parse().ok()?;
    (line > 0).then_some((source, line, detail))
}

// Both the bundled engine and the CLI report one-based character columns.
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

// Imported sources have a path in both --check and --lsp diagnostics.
// A directory name can itself contain " line " or a colon.
pub fn module_error(message: &str) -> Option<(Location, &str)> {
    let error = message
        .strip_prefix("Runtime error: ")
        .unwrap_or(message)
        .strip_prefix("Runtime Error at ")?;
    if error.starts_with("line ") {
        return None;
    }
    error.match_indices(" line ").find_map(|(i, sep)| {
        let (position, detail) = error[i + sep.len()..].split_once(": ")?;
        Some((location(&error[..i], position)?, detail))
    })
}

pub fn diagnostic_location(message: &str, entry: &str) -> Option<Location> {
    let message = message.strip_prefix("[stderr] ").unwrap_or(message);
    // Output replaces snapshot paths with the entry name before a click is handled.
    // MSYS tools can report a rooted path without a Windows drive prefix.
    let script_source =
        |path: &str| Path::new(path).has_root() || (entry == MEMORY_ENTRY && path == entry);
    if let Some((path, line, _)) =
        bash_diagnostic(message).filter(|(path, _, _)| script_source(path))
    {
        return Some(Location {
            source: path.into(),
            line,
            column: 0,
        });
    }
    if let Some(frame) = message.trim_start().strip_prefix("File \"") {
        let (path, tail) = frame.rsplit_once("\", line ")?;
        let line = tail
            .split_once(", in ")
            .map_or(tail, |(n, _)| n)
            .parse()
            .ok()?;
        return (line > 0 && script_source(path)).then(|| Location {
            source: path.into(),
            line,
            column: 0,
        });
    }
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
        return module_error(message).map(|(at, _)| at);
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
    use super::{diagnostic_location, RuntimeOptions, MEMORY_ENTRY};

    #[test]
    fn untitled_python_and_bash_diagnostics_still_link_to_the_buffer() {
        for message in [
            r#"[stderr]   File "<memory>", line 4, in <module>"#,
            "[stderr] <memory>: line 4: command not found",
        ] {
            let at = diagnostic_location(message, MEMORY_ENTRY).unwrap();
            assert_eq!(at.source, MEMORY_ENTRY);
            assert_eq!((at.line, at.column), (4, 0));
            assert!(diagnostic_location(message, "/project/saved.py").is_none());
        }
    }

    #[test]
    fn only_an_advertised_lsp_option_starts_the_server() {
        assert!(RuntimeOptions::from_help("  --lsp   Language Server Protocol").lsp);
        assert!(!RuntimeOptions::from_help("  --dap   see also --lsp\n  --lsp-log FILE").lsp);
    }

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
