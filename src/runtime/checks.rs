use super::{diagnostic_location, lists_option, Temporary};
use crate::language::{script_source, tcsh, Language, PieceKind, Syntax};
use crate::process::Process;
use crate::resolver::DocumentImports;
use propertee_core::{Engine, EngineError};
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub enum CheckResult {
    Builtin,
    Passed,
    Diagnostic(String, Option<(u32, u32)>),
}

impl CheckResult {
    fn module(
        imports: &DocumentImports,
        source: &str,
        line: u32,
        column: u32,
        detail: &str,
    ) -> Self {
        let file = Path::new(source);
        let relative = file
            .strip_prefix(crate::file::path_key(imports.resolver.root()))
            .unwrap_or(file);
        Self::Diagnostic(
            format!("{detail} ({}:{line}:{column})", relative.display()),
            imports.position_for(source),
        )
    }

    // Use the runtime's non-executing load gate, including version checks,
    // duplicate aliases, indirect dependencies and circular imports.
    pub fn bundled(text: &str, imports: Option<DocumentImports>) -> Self {
        let mut engine = Engine::new();
        engine.set_stack_size(propertee_cli::stack::stack_size());
        if let Some(doc) = &imports {
            engine.set_module_resolver(Some(doc.resolver.clone()));
        }
        let position = |line: i32, col: i32| (line > 0).then_some((line as u32, col.max(0) as u32));
        match engine.check(&script_source(text)) {
            Ok(()) => Self::Passed,
            Err(EngineError::Syntax(e)) => Self::Diagnostic(e.message, position(e.line, e.col)),
            Err(EngineError::Runtime(e)) => {
                let at = position(e.line, e.col);
                if let (Some(doc), Some(source), Some((line, col))) = (&imports, &e.source_id, at) {
                    return Self::module(doc, source, line, col + 1, &e.message);
                }
                Self::Diagnostic(
                    format!("load error at {}:{} - {}", e.line, e.column(), e.message),
                    at,
                )
            }
            Err(e) => Self::Diagnostic(e.to_string(), None),
        }
    }
}

// Compile the unsaved UTF-8 text, without importing it or writing bytecode.
// Reuse the editor's one-based diagnostic format.
const PYTHON_CHECK: &str = r#"
import sys
try:
    compile(sys.stdin.buffer.read().decode('utf-8'), '<buffer>', 'exec')
except SyntaxError as error:
    line = max(1, error.lineno or 1)
    column = max(1, error.offset or 1)
    sys.exit(f"syntax error at {line}:{column} - {error.msg}")
"#;

enum Stage {
    Probe(PathBuf),
    Check,
    Bash,
    Shell(Option<CheckResult>),
}

pub struct SyntaxCheck {
    stage: Stage,
    child: Process,
    snapshot: Temporary,
    capture: Temporary,
    imports: Option<DocumentImports>,
    pub revision: u64,
    pub path: PathBuf,
}

impl SyntaxCheck {
    /// None selects the built-in ProperTee parser, without launching a process.
    pub fn start(
        language: Language,
        runtime: Option<&Path>,
        path: &Path,
        text: &str,
        revision: u64,
        syntax: Option<&Syntax>,
    ) -> io::Result<Option<Self>> {
        let (mut command, snapshot, stage) = match language {
            Language::ProperTee | Language::Json => {
                let Some(runtime) = runtime else {
                    return Ok(None);
                };
                let mut command = Command::new(runtime);
                command.arg("--help");
                (
                    command,
                    Temporary::snapshot(&script_source(text))?,
                    Stage::Probe(runtime.to_owned()),
                )
            }
            Language::Python => {
                let mut command = Command::new(language.interpreter());
                #[cfg(windows)]
                command.args(["-X", "utf8"]);
                command.args(["-I", "-S", "-Wignore", "-c", PYTHON_CHECK]);
                (command, Temporary::snapshot(text)?, Stage::Check)
            }
            Language::Bash => {
                let mut command = Command::new(language.interpreter());
                // Use a predictable diagnostic prefix and never source BASH_ENV.
                command
                    .args(["--noprofile", "--norc", "-n"])
                    .env_remove("BASH_ENV")
                    .env("LC_ALL", "C");
                let source = text.replace("\r\n", "\n").replace('\r', "\n");
                (command, Temporary::snapshot(&source)?, Stage::Bash)
            }
            Language::Tcsh | Language::Csh => {
                let mut command = Command::new(language.interpreter());
                command.args(["-f", "-n"]);
                let source = text.replace("\r\n", "\n").replace('\r', "\n");
                (
                    command,
                    Temporary::snapshot(&source)?,
                    Stage::Shell(shell_blocks(&source)),
                )
            }
            Language::Plain => return Err(io::Error::other("No checker for plain text")),
        };
        let (capture, file) = Temporary::create()?;
        if matches!(stage, Stage::Probe(_)) {
            command
                .stdin(Stdio::null())
                .stdout(file)
                .stderr(Stdio::null());
        } else {
            // File-backed stdin keeps a large buffer from blocking the event loop.
            command
                .stdin(File::open(&snapshot.0)?)
                .stdout(Stdio::null())
                .stderr(file);
        }
        let child = Process::spawn(&mut command).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("{}: {err}", command.get_program().to_string_lossy()),
            )
        })?;
        Ok(Some(Self {
            stage,
            snapshot,
            capture,
            child,
            revision,
            imports: syntax.and_then(|s| DocumentImports::new(path, s.imports(text))),
            path: path.to_owned(),
        }))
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
        if let Stage::Probe(runtime) = &self.stage {
            if !status.success() {
                return Err(io::Error::other(format!(
                    "runtime --help failed ({status})"
                )));
            }
            if !lists_option(&text, "--check") {
                return Ok(Some(CheckResult::Builtin));
            }
            let file = File::create(&self.capture.0)?;
            let path = std::path::absolute(&self.path)?;
            let root = self
                .imports
                .as_ref()
                .map(|i| i.resolver.root())
                .or_else(|| path.parent())
                .unwrap_or(Path::new("."));
            self.child = Process::spawn(
                Command::new(runtime)
                    .arg("--check")
                    .arg("--module-root")
                    .arg(root)
                    .arg(&self.snapshot.0)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(file),
            )?;
            self.stage = Stage::Check;
            return Ok(None);
        }
        if matches!(self.stage, Stage::Bash) {
            // Bash reports a line, but no column. Some versions report an
            // unterminated here-document as a warning with a zero exit code.
            if let Some((_, line, detail)) = text.lines().find_map(super::bash_diagnostic) {
                let label = if status.success() {
                    "Bash warning"
                } else {
                    "syntax error"
                };
                return Ok(Some(CheckResult::Diagnostic(
                    format!("{label} at {line}:1 - {detail}"),
                    Some((line, 0)),
                )));
            }
        }
        if status.success() {
            if let Stage::Shell(problem) = &mut self.stage {
                return Ok(Some(problem.take().unwrap_or(CheckResult::Passed)));
            }
            return Ok(Some(CheckResult::Passed));
        }
        let entry = self.path.to_string_lossy();
        let message = text
            .trim()
            .replace(self.snapshot.0.to_string_lossy().as_ref(), &entry);
        if let (Some(doc), Some((at, detail))) = (&self.imports, super::module_error(&message)) {
            return Ok(Some(CheckResult::module(
                doc,
                &at.source,
                at.line,
                at.column + 1,
                detail,
            )));
        }
        let at = diagnostic_location(&message, &entry)
            .filter(|at| at.source == entry)
            .map(|at| (at.line, at.column));
        let message = if message.is_empty() {
            format!("syntax check failed ({status})")
        } else {
            message
        };
        Ok(Some(CheckResult::Diagnostic(message, at)))
    }
}

// The non-executing shells accept unfinished loops and conditionals. Only check
// recognizable block commands, and defer to the shell for here-document input.
fn shell_blocks(source: &str) -> Option<CheckResult> {
    let mut blocks = Vec::new();
    let mut lines = source.lines().enumerate();
    while let Some((index, first)) = lines.next() {
        let mut line = Cow::Borrowed(first);
        while line.ends_with('\\') {
            let (_, next) = lines.next()?;
            line.to_mut().pop();
            line.to_mut().push_str(next);
        }
        let mut words = Vec::new();
        for token in tcsh::tokens(&line) {
            let piece = token.piece;
            match piece.kind {
                PieceKind::Whitespace | PieceKind::LineComment => continue,
                PieceKind::Symbol if line[piece.start..].starts_with("<<") => return None,
                PieceKind::String => words.push(""),
                _ => words.push(piece.text(&line)),
            }
        }
        for command in words.split(|word| *word == ";") {
            let close = match command {
                ["if", "(", .., ")", "then"] => "endif",
                ["while", "(", .., ")"] | ["foreach", _, "(", .., ")"] => "end",
                ["switch", "(", .., ")"] => "endsw",
                ["end" | "endif" | "endsw"] => {
                    if blocks
                        .last()
                        .is_some_and(|&(close, _, _)| close == command[0])
                    {
                        blocks.pop();
                    }
                    continue;
                }
                _ => continue,
            };
            let column = first.chars().take_while(|c| c.is_whitespace()).count() as u32;
            blocks.push((close, index as u32 + 1, column));
        }
    }
    let (close, line, column) = blocks.pop()?;
    Some(CheckResult::Diagnostic(
        format!("syntax error at {line}:{} - missing {close}", column + 1),
        Some((line, column)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn shell_blocks_locate_unclosed_headers_and_ignore_quoted_commands() {
        for (header, closing) in [
            ("if ($#argv > 0) then # ok", "endif"),
            ("foreach item (a b)", "end"),
            ("while(1)", "end"),
            ("switch ($status)", "endsw"),
        ] {
            let text = format!("echo ready\n  {header}\n  echo '{closing}'\n");
            let Some(CheckResult::Diagnostic(message, at)) = shell_blocks(&text) else {
                panic!("missing {closing} went undetected");
            };
            assert_eq!(at, Some((2, 2)));
            assert!(message.ends_with(&format!("missing {closing}")));
            assert!(shell_blocks(&format!("{text}{closing}\n")).is_none());
        }
        let valid = concat!(
            "if (1) echo then\n",
            "if (1) then\n",
            "  foreach i (one \\\n   two)\n",
            "    echo \"if (#) then\"\n  end\n",
            "else if (0) then\n  echo x\nendif\n",
            "# while (1)\n",
        );
        assert!(shell_blocks(valid).is_none());
        assert!(shell_blocks("cat << EOF\nif (1) then\nEOF\n").is_none());
    }

    // Exercise the real interpreters when installed, without requiring tcsh on
    // all build hosts. An explicit ProperTee path must not override them.
    fn check(language: Language, source: &str) -> Option<CheckResult> {
        let mut checker = match SyntaxCheck::start(
            language,
            Some(Path::new("unused/propertee2")),
            Path::new("unsaved"),
            source,
            1,
            None,
        ) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            result => result.unwrap().unwrap(),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = checker.poll().unwrap() {
                return Some(result);
            }
            assert!(Instant::now() < deadline, "syntax check did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn python_compiles_without_executing_and_reports_character_columns() {
        let Some(result) = check(Language::Python, "raise RuntimeError('never run')") else {
            return;
        };
        assert!(matches!(result, CheckResult::Passed));
        assert!(matches!(
            check(Language::Python, "pass\r\nprint('끝'))\r\n"),
            Some(CheckResult::Diagnostic(_, Some((2, 10))))
        ));
    }

    #[test]
    fn bash_checks_the_buffer_without_executing_it_or_reading_tcsh_blocks() {
        let Some(result) = check(Language::Bash, "if true; then\r\n exit 42\r\nfi\r\n") else {
            return;
        };
        assert!(matches!(result, CheckResult::Passed));
        assert!(matches!(
            check(Language::Bash, "# example\rif ; then\rfi\r"),
            Some(CheckResult::Diagnostic(_, Some((2, 0))))
        ));
    }

    #[test]
    fn shells_parse_without_running_and_keep_native_errors() {
        for language in [Language::Tcsh, Language::Csh] {
            let Some(result) = check(language, "exit 42\n") else {
                continue;
            };
            assert!(matches!(result, CheckResult::Passed));
            assert!(matches!(
                check(language, "echo \"unclosed\n"),
                Some(CheckResult::Diagnostic(_, _))
            ));
            assert!(matches!(
                check(language, "echo ok\rwhile (1)\r"),
                Some(CheckResult::Diagnostic(_, Some((2, 0))))
            ));
        }
    }
}
