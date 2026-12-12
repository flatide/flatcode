use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub struct ScriptFile {
    pub path: Option<PathBuf>,
    pub original: Option<String>,
}

// Resolve the existing parent as well, so two spellings of a not-yet-saved file share a tab.
pub fn path_key(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    for ancestor in absolute.ancestors() {
        if let Ok(mut key) = fs::canonicalize(ancestor) {
            for part in absolute
                .strip_prefix(ancestor)
                .expect("ancestor of path")
                .components()
            {
                match part {
                    Component::Normal(name) => key.push(name),
                    Component::ParentDir => {
                        key.pop();
                    }
                    _ => {}
                }
            }
            return key;
        }
    }
    absolute
}

impl ScriptFile {
    pub fn has_extension(&self, extension: &str) -> bool {
        self.path
            .as_deref()
            .and_then(Path::extension)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
    }

    pub fn supports_syntax(&self) -> bool {
        self.has_extension("tee") || self.has_extension("json")
    }

    pub fn open(path: PathBuf) -> io::Result<Self> {
        let original = match fs::metadata(&path) {
            Ok(meta) if meta.is_file() => Some(fs::read_to_string(&path)?),
            Ok(_) => return Err(io::Error::other("expected a regular file")),
            Err(e) if e.kind() == ErrorKind::NotFound => match path.symlink_metadata() {
                Err(missing) if missing.kind() == ErrorKind::NotFound => None,
                _ => return Err(e),
            },
            Err(e) => return Err(e),
        };
        Ok(Self {
            path: Some(path),
            original,
        })
    }

    pub fn dirty(&self, text: &str) -> bool {
        text != self.original.as_deref().unwrap_or("")
    }

    pub fn save(&mut self, path: PathBuf, text: &str) -> io::Result<()> {
        let same_path = self
            .path
            .as_ref()
            .is_some_and(|p| p == &path || path_key(p) == path_key(&path));
        let expected = if same_path {
            self.original.as_deref()
        } else {
            None
        };
        write_script(&path, text, expected)?;
        self.original = Some(text.to_owned());
        self.path = Some(path);
        Ok(())
    }
}

pub(crate) fn temporary_file(dir: &Path, private: bool) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".flatcode-{}-{id}.tmp", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if private { 0o600 } else { 0o666 });
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

pub(crate) fn state_directory() -> Option<PathBuf> {
    let directory = |key: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    directory("XDG_STATE_HOME")
        .or_else(|| directory("HOME").map(|home| home.join(".local/state")))
        .map(|dir| dir.join("flatcode"))
}

// Publish private user state in one rename, so a reader never sees a partial write.
pub(crate) fn write_state(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("missing state directory"))?;
    let (temp, mut file) = temporary_file(directory, true)?;
    let result = (|| {
        write(&mut file)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn write_script(path: &Path, text: &str, expected: Option<&str>) -> io::Result<()> {
    // Replace the target of an existing symlink, keeping the user's link intact.
    let target = if expected.is_some() {
        fs::canonicalize(path)?
    } else {
        path.to_owned()
    };
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let (temp, mut file) = temporary_file(dir, expected.is_some())?;
    let result = (|| {
        file.write_all(text.as_bytes())?;
        if let Some(original) = expected {
            let meta = fs::metadata(&target)?;
            if !meta.is_file() {
                return Err(io::Error::other("expected a regular file"));
            }
            // Serialize competing editor saves and compare the live path under the lock
            // (a previous writer may already have replaced the inode we opened).
            let destination = OpenOptions::new().write(true).open(&target)?;
            destination.try_lock()?;
            if fs::read(&target)? != original.as_bytes() {
                return Err(io::Error::other(
                    "file changed on disk. Use Save As to keep your edits.",
                ));
            }
            file.set_permissions(meta.permissions())?;
            file.sync_all()?;
            fs::rename(&temp, &target)
        } else {
            file.sync_all()?;
            // Publish a complete new file only if the name is still free.
            fs::hard_link(&temp, &target).map_err(|e| {
                if e.kind() == ErrorKind::AlreadyExists {
                    io::Error::new(
                        e.kind(),
                        "file already exists. Choose another name or open it first.",
                    )
                } else {
                    e
                }
            })
        }
    })();
    drop(file);
    let _ = fs::remove_file(temp);
    result
}
