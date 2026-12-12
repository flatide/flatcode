use super::{Document, Editor, Mode};
use crate::file::{path_key, write_state, ScriptFile};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const HEADER: &[u8] = b"flatcode-tabs-v1\0";

// Paths are native Unix bytes. Only NUL is unavailable in a file name.
struct SavedTab<'a> {
    active: bool,
    row: usize,
    column: usize,
    path: &'a Path,
}

impl<'a> SavedTab<'a> {
    fn parse(record: &'a [u8]) -> Option<Self> {
        let mut fields = record.splitn(4, |&byte| byte == b'\t');
        let active = match fields.next()? {
            b"1" => true,
            b"0" => false,
            _ => return None,
        };
        let row = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
        let column = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
        let path = Path::new(OsStr::from_bytes(fields.next()?));
        path.is_absolute().then_some(Self {
            active,
            row,
            column,
            path,
        })
    }
}

impl Editor {
    pub fn save_session(&self, directory: &Path) -> io::Result<()> {
        fs::create_dir_all(directory)?;
        write_state(&directory.join("session"), |file| {
            file.write_all(HEADER)?;
            for (index, doc) in self.tabs.iter().enumerate() {
                let Some(path) = &doc.file.path else { continue };
                if doc.file.original.is_none() {
                    continue; // A path supplied on the command line but never saved.
                }
                let path = std::path::absolute(path)?;
                let active = u8::from(index == self.active);
                write!(
                    file,
                    "{active}\t{}\t{}\t",
                    doc.buffer.row(),
                    doc.buffer.column()
                )?;
                file.write_all(path.as_os_str().as_bytes())?;
                file.write_all(b"\0")?;
            }
            Ok(())
        })
    }

    pub fn from_session(mode: Mode, directory: &Path) -> io::Result<Self> {
        let mut editor = Self::new(ScriptFile::default(), mode);
        let data = match fs::read(directory.join("session")) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(editor),
            Err(e) => return Err(e),
        };
        let records = data
            .strip_prefix(HEADER)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid session header"))?;
        let mut seen = HashMap::new();
        let mut tabs = Vec::new();
        let mut active = 0;
        for tab in records.split(|&byte| byte == 0).filter_map(SavedTab::parse) {
            let key = path_key(tab.path);
            if let Some(&index) = seen.get(&key) {
                if tab.active {
                    active = index;
                }
                continue;
            }
            // Missing, unreadable and non-UTF-8 files must not block the other tabs.
            let Ok(file) = ScriptFile::open(tab.path.to_owned()) else {
                continue;
            };
            if file.original.is_none() {
                continue;
            }
            let mut doc = Document::new(file, mode);
            let row = tab.row.min(doc.buffer.rows() - 1);
            let cursor = doc.buffer.offset_at_column(row, tab.column);
            doc.buffer.go(cursor, false);
            if mode == Mode::ViNormal {
                doc.buffer.clamp_vi();
            }
            if tab.active {
                active = tabs.len();
            }
            seen.insert(key, tabs.len());
            tabs.push(doc);
        }
        if !tabs.is_empty() {
            editor.tabs = tabs;
            editor.active = active;
        }
        Ok(editor)
    }
}
