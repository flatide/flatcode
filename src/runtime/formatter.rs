//! External formatters read a snapshot on stdin and write to stdout. The
//! filename is only a hint for settings discovery and diagnostics.
use super::Temporary;
use crate::language::{line_ending, Language};
use rustix::process::{kill_process_group, Pid, Signal};
use std::env;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

pub struct Format {
    pub path: PathBuf,
    pub revision: u64,
    child: Child,
    deadline: Instant,
    program: PathBuf,
    output: Temporary,
    errors: Temporary,
    newline: String,
    final_newline: bool,
    has_code: bool,
}

impl Format {
    pub fn start(language: Language, path: &Path, source: &str, revision: u64) -> io::Result<Self> {
        let (key, fallback) = match language {
            Language::Python => ("FLATCODE_RUFF", "ruff"),
            Language::Bash => ("FLATCODE_SHFMT", "shfmt"),
            _ => return Err(io::Error::other("No external formatter for this file")),
        };
        let program = env::var_os(key)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| fallback.into());
        Self::spawn(Command::new(program), language, path, source, revision)
    }

    fn spawn(
        mut command: Command,
        language: Language,
        path: &Path,
        source: &str,
        revision: u64,
    ) -> io::Result<Self> {
        // Private, file-backed streams avoid blocking on a full pipe in either
        // direction. The child keeps its input descriptor after we unlink it.
        let input = Temporary::snapshot(source)?;
        let (output, stdout) = Temporary::create()?;
        let (errors, stderr) = Temporary::create()?;
        let program = PathBuf::from(command.get_program());
        if language == Language::Bash {
            command.args(["-ln", "bash", "-filename"]);
        } else {
            command.args(["format", "-", "--stdin-filename"]);
        }
        let child = command
            .arg(std::path::absolute(path)?)
            .process_group(0)
            .stdin(File::open(&input.0)?)
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("{} format: {e}", program.display())))?;
        Ok(Self {
            path: path.to_owned(),
            revision,
            child,
            deadline: Instant::now() + Duration::from_secs(30),
            program,
            output,
            errors,
            newline: line_ending(source).to_owned(),
            final_newline: source.ends_with(['\r', '\n']),
            has_code: !source.trim().is_empty(),
        })
    }

    pub fn poll(&mut self) -> io::Result<Option<String>> {
        self.result().map_err(|e| {
            io::Error::new(e.kind(), format!("{} format: {e}", self.program.display()))
        })
    }

    fn result(&mut self) -> io::Result<Option<String>> {
        let Some(status) = self.child.try_wait()? else {
            if Instant::now() >= self.deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
            }
            return Ok(None);
        };
        if !status.success() {
            let mut bytes = Vec::new();
            File::open(&self.errors.0)?
                .take(4096)
                .read_to_end(&mut bytes)?;
            let detail = String::from_utf8_lossy(&bytes);
            return Err(io::Error::other(if detail.trim().is_empty() {
                status.to_string()
            } else {
                detail.trim().to_owned()
            }));
        }
        let mut text = fs::read_to_string(&self.output.0)?;
        if self.has_code && text.trim().is_empty() {
            return Err(io::Error::other("formatter returned empty output"));
        }
        if text.contains('\r') {
            text = text.replace("\r\n", "\n").replace('\r', "\n");
        }
        if self.final_newline && !text.ends_with('\n') {
            text.push('\n');
        } else if !self.final_newline && text.ends_with('\n') {
            text.pop();
        }
        if self.newline != "\n" {
            text = text.replace('\n', &self.newline);
        }
        Ok(Some(text))
    }
}

impl Drop for Format {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = kill_process_group(Pid::from_child(&self.child), Signal::KILL);
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn formatter(source: &str) -> Format {
        // Exercise the exact command, stdin and stdout plumbing without Ruff.
        let mut command = Command::new("/bin/sh");
        command.args(["-c", r#"
            [ "$#" = 4 ] && [ "$1" = format ] && [ "$2" = - ] && [ "$3" = --stdin-filename ] || exit 2
            case "$4" in /*"/my project/demo.py") ;; *) exit 3 ;; esac
            IFS= read -r first
            case "$first" in
              name=*) printf 'name = "한글"\nvalue = 1\n' ;;
              bad) echo partial; echo "parse failed" >&2; exit 2 ;;
              empty) exit 0 ;;
              invalid) printf '\377' ;;
              wait) exec sleep 10 ;;
              *) exit 4 ;;
            esac
        "#, "ruff"]);
        Format::spawn(
            command,
            Language::Python,
            Path::new("my project/demo.py"),
            source,
            42,
        )
        .unwrap()
    }

    fn finish(source: &str) -> io::Result<String> {
        let mut job = formatter(source);
        assert_eq!(job.revision, 42);
        assert_eq!(job.path, Path::new("my project/demo.py"));
        loop {
            if let Some(text) = job.poll()? {
                return Ok(text);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn shfmt_gets_bash_dialect_and_unsaved_text_on_stdin() {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"
            [ "$#" = 4 ] && [ "$1" = -ln ] && [ "$2" = bash ] && [ "$3" = -filename ] || exit 2
            case "$4" in /*"/my project/demo.txt") ;; *) exit 3 ;; esac
            IFS= read -r first
            [ "$first" = "echo   한글" ] || exit 4
            printf 'echo 한글\n'
        "#,
            "shfmt",
        ]);
        let mut job = Format::spawn(
            command,
            Language::Bash,
            Path::new("my project/demo.txt"),
            "echo   한글",
            1,
        )
        .unwrap();
        loop {
            if let Some(text) = job.poll().unwrap() {
                assert_eq!(text, "echo 한글");
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn ruff_uses_stdin_and_preserves_line_endings() {
        for newline in ["\n", "\r", "\r\n"] {
            for end in ["", newline] {
                let input = format!("name='한글'{newline}value=1{end}");
                let expected = format!("name = \"한글\"{newline}value = 1{end}");
                assert_eq!(finish(&input).unwrap(), expected);
            }
        }
    }

    #[test]
    fn ruff_never_applies_partial_empty_or_invalid_output() {
        assert_eq!(
            finish("bad").unwrap_err().to_string(),
            "/bin/sh format: parse failed"
        );
        assert!(finish("empty").is_err());
        assert_eq!(
            finish("invalid").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn ruff_timeout_allows_cancelling_and_removing_the_capture_files() {
        let mut job = formatter("wait");
        assert!(job.poll().unwrap().is_none());
        job.deadline = Instant::now();
        assert_eq!(job.poll().unwrap_err().kind(), io::ErrorKind::TimedOut);
        let output = job.output.0.clone();
        let errors = job.errors.0.clone();
        drop(job);
        assert!(!output.exists() && !errors.exists());
    }
}
