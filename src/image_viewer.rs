use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};

#[derive(Default)]
pub struct OutputImages {
    pub selected: Option<PathBuf>,
    jobs: Vec<JoinHandle<io::Result<()>>>,
}

impl OutputImages {
    pub fn open(&mut self, path: PathBuf, multi: bool) -> String {
        let message = format!("Opening image {}", path.display());
        match thread::Builder::new()
            .name("flatcode-image".into())
            .spawn(move || launch(&path, multi))
        {
            Ok(job) => {
                self.jobs.push(job);
                message
            }
            Err(error) => format!("Cannot start image viewer: {error}"),
        }
    }

    pub fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub fn poll_error(&mut self) -> Option<String> {
        let mut message = None;
        for job in self.jobs.extract_if(.., |job| job.is_finished()) {
            let result = job
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("viewer worker stopped")));
            if let Err(error) = result {
                message = Some(format!("Cannot open image: {error}"));
            }
        }
        message
    }
}

fn launch(path: &Path, multi: bool) -> io::Result<()> {
    let metadata = fs::metadata(path)
        .map_err(|error| io::Error::new(error.kind(), format!("{error}: {}", path.display())))?;
    if !metadata.is_file() {
        return Err(io::Error::other(format!(
            "{} is not a file",
            path.display()
        )));
    }
    let viewer = std::env::var_os("FLATCODE_IMAGE_VIEWER")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("flateyes"));
    let mut cmd = Command::new(&viewer);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    if multi {
        cmd.arg("--multi");
    }
    let mut child = cmd
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("viewer {}: {error}", viewer.to_string_lossy()),
            )
        })?;
    // GTK and portable launchers can write diagnostics throughout the window's lifetime.
    // Drain the pipe off the UI thread and keep only a bounded excerpt for the status line.
    let mut details = Vec::new();
    let mut stderr = child.stderr.take().expect("piped stderr");
    let _ = (&mut stderr).take(2048).read_to_end(&mut details);
    let _ = io::copy(&mut stderr, &mut io::sink());
    let status = child.wait()?;
    if status.success() {
        return Ok(());
    }
    let details = String::from_utf8_lossy(&details);
    Err(io::Error::other(
        match details.lines().map(str::trim).find(|line| !line.is_empty()) {
            Some(line) => format!("{line} ({status})"),
            None => format!("{} ({status})", path.display()),
        },
    ))
}
