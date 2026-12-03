use super::Input;
use crossterm::event::{KeyCode, KeyEvent};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

pub struct Entry {
    pub name: OsString,
    pub is_dir: bool,
    pub marked: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BrowserPurpose {
    Open,
    Split,
    Compare,
}

pub(super) enum Selection {
    Open(Vec<PathBuf>, bool),
    Compare(PathBuf),
}

pub struct FileBrowser {
    pub purpose: BrowserPurpose,
    pub directory: PathBuf,
    pub entries: Vec<Entry>,
    pub selected: usize,
    pub input: Input,
    pub listing_error: Option<String>,
}

fn entries_in(directory: &Path) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if kind.is_dir() || kind.is_file() || kind.is_symlink() {
            entries.push(Entry {
                name: entry.file_name(),
                marked: false,
                is_dir: kind.is_dir() || kind.is_symlink() && entry.path().is_dir(),
            });
        }
    }
    entries.sort_unstable_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    Ok(entries)
}

impl FileBrowser {
    pub(super) fn new(file: Option<&Path>, purpose: BrowserPurpose) -> Self {
        let directory = file
            .and_then(Path::parent)
            .filter(|path| path.is_dir())
            .unwrap_or(Path::new("."));
        Self::at(directory, file.and_then(Path::file_name), purpose)
    }

    fn at(directory: &Path, focus: Option<&OsStr>, purpose: BrowserPurpose) -> Self {
        let directory = std::path::absolute(directory).unwrap_or_else(|_| directory.to_owned());
        // Keep the route through directory symlinks, but resolve explicit ".."
        // components so successive parent commands always move upward.
        let directory = if directory
            .components()
            .any(|part| part == Component::ParentDir)
        {
            fs::canonicalize(&directory).unwrap_or(directory)
        } else {
            directory
        };
        let (mut entries, listing_error) = match entries_in(&directory) {
            Ok(entries) => (entries, None),
            Err(error) => (Vec::new(), Some(format!("Cannot list directory: {error}"))),
        };
        let has_parent = directory.parent().is_some();
        if has_parent {
            entries.insert(
                0,
                Entry {
                    name: "..".into(),
                    marked: false,
                    is_dir: true,
                },
            );
        }
        let selected = focus
            .and_then(|name| entries.iter().position(|entry| entry.name == name))
            .unwrap_or(usize::from(has_parent && entries.len() > 1));
        Self {
            purpose,
            directory,
            entries,
            selected,
            input: Input::default(),
            listing_error,
        }
    }

    fn parent(&mut self) {
        if let Some(parent) = self.directory.parent() {
            *self = Self::at(parent, self.directory.file_name(), self.purpose);
        }
    }

    pub fn first_visible(&self, rows: usize) -> usize {
        self.selected
            .saturating_sub(rows / 2)
            .min(self.entries.len().saturating_sub(rows))
    }

    pub fn select(&mut self, index: usize) {
        self.selected = index.min(self.entries.len().saturating_sub(1));
        self.input.value.clear();
        self.input.cursor = 0;
    }

    pub fn move_by(&mut self, delta: isize) {
        self.select(self.selected.saturating_add_signed(delta));
    }

    pub fn toggle_mark(&mut self) {
        if let Some(entry) = self
            .entries
            .get_mut(self.selected)
            .filter(|entry| !entry.is_dir)
        {
            entry.marked = !entry.marked;
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent, rows: usize) {
        let browsing = self.input.value.is_empty();
        match key.code {
            KeyCode::Tab if browsing && self.purpose != BrowserPurpose::Compare => {
                self.toggle_mark();
                self.move_by(1);
            }
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::PageUp => self.move_by(-(rows as isize)),
            KeyCode::PageDown => self.move_by(rows as isize),
            KeyCode::Home if browsing => self.select(0),
            KeyCode::End if browsing => self.select(self.entries.len()),
            KeyCode::Left | KeyCode::Backspace if browsing => self.parent(),
            _ => self.input.edit(key),
        }
    }

    pub(super) fn activate(&mut self, include_marked: bool) -> Option<Selection> {
        let typed = !self.input.value.is_empty();
        if include_marked && !typed && self.purpose != BrowserPurpose::Compare {
            let paths: Vec<_> = self
                .entries
                .iter()
                .filter(|entry| entry.marked)
                .map(|entry| self.directory.join(&entry.name))
                .collect();
            if !paths.is_empty() {
                return Some(Selection::Open(paths, true));
            }
        }
        let (name, is_dir) = if typed {
            (
                Path::new(&self.input.value),
                self.input.value.ends_with(std::path::MAIN_SEPARATOR),
            )
        } else {
            let entry = self.entries.get(self.selected)?;
            (Path::new(&entry.name), entry.is_dir)
        };
        if name == Path::new("..") {
            self.parent();
            return None;
        }
        let path = self.directory.join(name);
        if is_dir || path.is_dir() {
            *self = Self::at(&path, None, self.purpose);
            None
        } else {
            Some(match self.purpose {
                BrowserPurpose::Open | BrowserPurpose::Split => Selection::Open(vec![path], !typed),
                BrowserPurpose::Compare => Selection::Compare(path),
            })
        }
    }
}
