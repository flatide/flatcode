use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

mod encoding;
pub use encoding::Encoding;

#[derive(Default)]
pub struct ScriptFile {
    pub path: Option<PathBuf>,
    pub original: Option<String>,
    pub encoding: Encoding,
    pub(crate) saved_encoding: Encoding,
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
            // Keep drive paths usable as process arguments, source IDs and file URIs.
            // Preserve extended paths when dropping the prefix could change the file.
            #[cfg(windows)]
            if let Some(drive) = key.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
                if drive.as_bytes().get(1..3) == Some(br":\")
                    && drive.encode_utf16().count() < 260
                    && !drive.split('\\').any(|p| p.ends_with([' ', '.']))
                {
                    return PathBuf::from(drive);
                }
            }
            return key;
        }
    }
    absolute
}

impl ScriptFile {
    pub fn from_bytes(path: PathBuf, bytes: &[u8]) -> io::Result<Self> {
        let (encoding, text) = Encoding::decode(bytes)?;
        Ok(Self {
            path: Some(path),
            original: Some(text),
            encoding,
            saved_encoding: encoding,
        })
    }

    pub fn open(path: PathBuf) -> io::Result<Self> {
        match fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {
                let bytes = fs::read(&path)?;
                Self::from_bytes(path, &bytes)
            }
            Ok(_) => Err(io::Error::other("expected a regular file")),
            Err(e) if e.kind() == ErrorKind::NotFound => match path.symlink_metadata() {
                Err(missing) if missing.kind() == ErrorKind::NotFound => Ok(Self {
                    path: Some(path),
                    ..Self::default()
                }),
                _ => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    // Reinterpret the loaded bytes only. A concurrent disk edit must still
    // be detected on the next save.
    pub fn redecode(&mut self, text: &str, encoding: Encoding) -> io::Result<&str> {
        if self.path.is_none() || self.original.is_none() || self.dirty(text) {
            return Err(io::Error::other(
                "Decoding requires a saved file without pending changes",
            ));
        }
        let bytes = self.saved_encoding.encode(text)?;
        let decoded = encoding.decode_as(&bytes)?;
        self.saved_encoding = encoding;
        self.encoding = encoding;
        Ok(self.original.insert(decoded))
    }

    pub fn dirty(&self, text: &str) -> bool {
        self.encoding != self.saved_encoding || text != self.original.as_deref().unwrap_or("")
    }

    pub fn save(&mut self, path: PathBuf, text: &str) -> io::Result<()> {
        let same_path = self
            .path
            .as_ref()
            .is_some_and(|p| p == &path || path_key(p) == path_key(&path));
        // Compare with the original bytes, even if the requested encoding has changed.
        let expected = if same_path {
            self.original
                .as_deref()
                .map(|s| self.saved_encoding.encode(s))
                .transpose()?
        } else {
            None
        };
        let bytes = self.encoding.encode(text)?;
        write_script(&path, &bytes, expected.as_deref())?;
        self.original = Some(text.to_owned());
        self.saved_encoding = self.encoding;
        self.path = Some(path);
        Ok(())
    }
}

pub(crate) fn temporary_file(dir: &Path, _private: bool) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".flatcode-{}-{id}.tmp", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if _private { 0o600 } else { 0o666 });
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
    let state = directory("XDG_STATE_HOME");
    #[cfg(windows)]
    let state = state.or_else(|| directory("LOCALAPPDATA"));
    state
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
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(windows)]
pub(crate) fn wide(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let mut value: Vec<_> = path.as_os_str().encode_wide().collect();
    if value.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"));
    }
    value.push(0);
    Ok(value)
}

// MoveFileW fails if the target already exists and also works on exFAT,
// where publishing a new file through a hard link is unavailable.
#[cfg(windows)]
fn publish_new(temp: &Path, target: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;
    let from = wide(temp)?;
    let to = wide(target)?;
    // SAFETY: Both buffers are live, NUL-terminated Windows paths.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
use fs::hard_link as publish_new;

fn write_script(path: &Path, bytes: &[u8], expected: Option<&[u8]>) -> io::Result<()> {
    // Replace the target of an existing symlink, keeping the user's link intact.
    let target = if expected.is_some() {
        fs::canonicalize(path)?
    } else {
        path.to_owned()
    };
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let (temp, mut file) = temporary_file(dir, expected.is_some())?;
    let result = (|| {
        file.write_all(bytes)?;
        if let Some(original) = expected {
            let meta = fs::metadata(&target)?;
            if !meta.is_file() {
                return Err(io::Error::other("expected a regular file"));
            }
            // Serialize competing editor saves and compare the live path under the lock
            // (a previous writer may already have replaced the inode we opened).
            let mut options = OpenOptions::new();
            options.write(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                // Deny writes and replacement until the contents have been verified.
                options
                    .read(true)
                    .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
            }
            let destination = options.open(&target)?;
            destination.try_lock()?;
            #[cfg(unix)]
            let current = fs::read(&target)?;
            #[cfg(windows)]
            let current = {
                use std::io::Read;
                // Windows byte-range locks also block reads on a second handle.
                let mut bytes = Vec::new();
                (&destination).read_to_end(&mut bytes)?;
                bytes
            };
            if current != original {
                return Err(io::Error::other(
                    "file changed on disk. Use Save As to keep your edits.",
                ));
            }
            file.set_permissions(meta.permissions())?;
            file.sync_all()?;
            drop(file);
            #[cfg(windows)]
            drop(destination);
            fs::rename(&temp, &target)
        } else {
            file.sync_all()?;
            drop(file);
            // Publish a complete new file only if the name is still free.
            publish_new(&temp, &target).map_err(|e| {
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
    let _ = fs::remove_file(temp);
    result
}
