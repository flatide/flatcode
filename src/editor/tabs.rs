use super::{Action, Document, Editor, Mode, Panel};
use crate::file::{path_key, ScriptFile};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

impl Editor {
    pub fn tabs(&self) -> &[Document] {
        &self.tabs
    }

    pub fn active_tab(&self) -> usize {
        self.active
    }

    pub fn select_tab(&mut self, index: usize) {
        if index != self.active && index < self.tabs.len() {
            self.reset_pending_input();
            self.active = index;
        }
    }

    pub fn cycle_tab(&mut self, next: bool) {
        let count = self.tabs.len();
        let offset = if next { 1 } else { count - 1 };
        self.select_tab((self.active + offset) % count);
    }

    fn new_tab_mode(&self) -> Mode {
        if self.mode == Mode::Standard {
            Mode::Standard
        } else {
            Mode::ViNormal
        }
    }

    pub(super) fn new_tab(&mut self) {
        self.tabs
            .push(Document::new(ScriptFile::default(), self.new_tab_mode()));
        self.select_tab(self.tabs.len() - 1);
    }

    pub(super) fn open_paths(&mut self, paths: Vec<PathBuf>, must_exist: bool) -> io::Result<()> {
        let Some(first_path) = paths.first() else {
            return Ok(());
        };
        let message = format!("Opened {}", first_path.display());
        let replace_start = self.tabs.len() == 1
            && self.file.path.is_none()
            && self.buffer.revision == 0
            && self.buffer.text().is_empty()
            && self.buffer.split_side().is_none()
            && self.buffer.breakpoints.is_empty()
            && self.execution.is_none();
        let mut focus = self.load_tabs(paths, must_exist)?;
        if replace_start {
            self.tabs.remove(0);
            focus -= 1;
        }
        self.panel = Panel::Editing;
        self.select_tab(focus);
        self.message = message;
        Ok(())
    }

    // Load the whole selection before changing any tabs or the active document.
    pub(super) fn load_tabs(&mut self, paths: Vec<PathBuf>, must_exist: bool) -> io::Result<usize> {
        let mut known: HashMap<_, _> = self
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(i, doc)| doc.file.path.as_deref().map(|p| (path_key(p), i)))
            .collect();
        let mut new_files = Vec::new();
        let mut focus = self.active;
        for (position, path) in paths.into_iter().enumerate() {
            let key = path_key(&path);
            let index = if let Some(&index) = known.get(&key) {
                index
            } else {
                let file = ScriptFile::open(path.clone()).map_err(|e| {
                    io::Error::new(e.kind(), format!("Open {}: {e}", path.display()))
                })?;
                if must_exist && file.original.is_none() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("File no longer exists: {}", path.display()),
                    ));
                }
                let index = self.tabs.len() + new_files.len();
                known.insert(key, index);
                new_files.push(file);
                index
            };
            if position == 0 {
                focus = index;
            }
        }
        let mode = self.new_tab_mode();
        self.tabs
            .extend(new_files.into_iter().map(|file| Document::new(file, mode)));
        Ok(focus)
    }

    pub fn from_paths(mode: Mode, paths: Vec<PathBuf>) -> io::Result<Self> {
        let mut editor = Self::new(ScriptFile::default(), mode);
        editor.open_paths(paths, false)?;
        editor.message.clear();
        Ok(editor)
    }

    pub(super) fn check_save_path(&self, path: &Path) -> io::Result<()> {
        let target = path_key(path);
        if self.tabs.iter().enumerate().any(|(i, doc)| {
            i != self.active
                && doc
                    .file
                    .path
                    .as_deref()
                    .is_some_and(|p| path_key(p) == target)
        }) {
            Err(io::Error::other("file is already open in another tab"))
        } else {
            Ok(())
        }
    }

    pub(super) fn close_tab(&mut self) {
        if self.dirty() {
            self.panel = Panel::Confirm(Action::Close);
        } else {
            self.finish(Action::Close);
        }
    }

    pub(super) fn quit_all(&mut self) {
        let count = self.tabs.len();
        let dirty = (0..count)
            .rev()
            .map(|i| (self.active + i) % count)
            .filter(|&i| self.tabs[i].dirty())
            .collect();
        self.finish(Action::Quit(dirty));
    }

    pub(super) fn finish(&mut self, action: Action) {
        match action {
            Action::Close if self.tabs.len() > 1 => {
                self.tabs.remove(self.active);
                self.active = self.active.min(self.tabs.len() - 1);
            }
            Action::Close => self.quit = true,
            Action::Quit(mut remaining) => {
                if let Some(index) = remaining.pop() {
                    self.select_tab(index);
                    self.panel = Panel::Confirm(Action::Quit(remaining));
                } else {
                    self.quit = true;
                }
            }
        }
    }

    pub fn tab_bar_visible(&self, height: u16) -> bool {
        self.tabs.len() > 1 && height >= 4 && !matches!(self.panel, Panel::Browser(_) | Panel::Help)
    }

    pub fn body_rows(&self, height: u16) -> usize {
        usize::from(height.saturating_sub(2)) - usize::from(self.tab_bar_visible(height))
    }
}
