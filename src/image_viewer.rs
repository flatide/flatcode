use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};

fn image_extension(ext: &str) -> bool {
    [
        "png", "jpg", "jpeg", "jpe", "jfif", "gif", "bmp", "webp", "tif", "tiff", "svg", "svgz",
        "ico", "avif", "heif", "heic", "tga", "pbm", "pgm", "ppm", "pnm", "xbm", "xpm",
    ]
    .iter()
    .any(|known| ext.eq_ignore_ascii_case(known))
}

pub fn selected_path(text: &str) -> Option<&Path> {
    let mut text = text.trim();
    if let Some(quote @ ('"' | '\'' | '`')) = text.chars().next() {
        text = text.strip_prefix(quote)?.strip_suffix(quote)?;
    }
    let path = Path::new(text);
    (path.is_absolute()
        && !text.chars().any(char::is_control)
        && image_extension(path.extension()?.to_str()?))
    .then_some(path)
}

// An unquoted path can contain spaces. Stop at the first complete image extension,
// allowing log punctuation after it, but not a suffix such as ".png.backup".
fn unquoted_path(text: &str) -> Option<&str> {
    for (dot, _) in text.match_indices('.') {
        let ext = &text[dot + 1..];
        let len = ext.bytes().take_while(u8::is_ascii_alphanumeric).count();
        if !image_extension(&ext[..len]) {
            continue;
        }
        let after = ext[len..].trim_start_matches('.').chars().next();
        if after.is_none_or(|c| c.is_whitespace() || r#",;:)]}>!?"'`|"#.contains(c)) {
            return Some(&text[..dot + 1 + len]);
        }
    }
    None
}

pub fn path_at(line: &str, byte: usize) -> Option<&Path> {
    let mut starts = line
        .match_indices('/')
        .filter_map(|(start, _)| {
            let prev = line[..start].chars().next_back();
            let boundary = prev.is_none_or(|c| c.is_whitespace() || r#"=:,;([{<"'`|"#.contains(c));
            (boundary && !(prev == Some(':') && line[start..].starts_with("//")))
                .then_some((start, prev))
        })
        .peekable();
    while let Some((start, prev)) = starts.next() {
        if start > byte {
            break;
        }
        let rest = &line[start..];
        let candidate = if let Some(quote @ ('"' | '\'' | '`')) = prev {
            rest.split_once(quote).map(|(inside, _)| inside)
        } else {
            let end = starts.peek().map_or(line.len(), |&(next, _)| next);
            unquoted_path(&line[start..end])
        };
        if let Some(path) = candidate
            .filter(|text| byte < start + text.len())
            .and_then(selected_path)
        {
            return Some(path);
        }
    }
    None
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_selection_preserves_literal_names_and_rejects_non_images() {
        let path = "/user/test/결과 $rev; [1].PNG";
        assert_eq!(selected_path(path), Some(Path::new(path)));
        assert_eq!(
            selected_path(&format!("  '{path}'\n")),
            Some(Path::new(path))
        );
        for text in [
            "image.png",
            "../a.png",
            "~/a.png",
            "file:///tmp/a.png",
            "/log.txt",
            "/one\n/two.png",
        ] {
            assert_eq!(selected_path(text), None);
        }
    }

    #[test]
    fn click_finds_only_the_image_covering_the_requested_byte() {
        let paths = [
            "/tmp/한 글.webp",
            "/tmp/plot(2).JPEG",
            "/tmp/file $x; 3.tiff",
        ];
        let line = format!(
            "그림=[{},{}] next=\"{}\". done",
            paths[0], paths[1], paths[2]
        );
        for path in paths {
            let start = line.find(path).unwrap();
            let end = start + path.len();
            for (offset, _) in path.char_indices() {
                assert_eq!(path_at(&line, start + offset), Some(Path::new(path)));
            }
            assert_eq!(path_at(&line, end), None);
        }
        for line in [
            "https://host/a.png",
            "file:///tmp/a.jpg",
            "dir/a.gif",
            "/tmp/a.png.bak",
            "done: /tmp/log.txt",
        ] {
            assert!(
                line.char_indices().all(|(i, _)| path_at(line, i).is_none()),
                "{line}"
            );
        }
        assert_eq!(path_at("/tmp/a.png.", 10), None);
        assert_eq!(path_at("/tmp/a.png.", 9), Some(Path::new("/tmp/a.png")));
    }
}
