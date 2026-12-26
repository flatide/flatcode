use super::{Action, BrowserPurpose, Document, Editor, Mode, Panel};
use crate::buffer::Buffer;
use crate::file::{path_key, ScriptFile};
use crate::language::lsp::{actions, Action as LspAction};
use std::collections::HashMap;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

impl Editor {
    pub fn tabs(&self) -> &[Document] {
        &self.tabs
    }

    pub fn active_tab(&self) -> usize {
        self.active
    }

    pub fn tab_buffer_mut(&mut self, index: usize) -> &mut Buffer {
        &mut self.tabs[index].buffer
    }

    // Store each divider as a fraction of the columns left after reserving pane minima.
    // Multi-file layouts remember the divider positions for each visible pane count.
    pub fn divider_ratio(&self, count: usize, boundary: usize) -> (usize, usize) {
        if boundary == 0 || boundary == count {
            return (boundary, count);
        }
        let preferred = if self.file_panes {
            self.file_dividers.get(&(count, boundary)).copied()
        } else {
            self.mirror_divider
        };
        preferred.unwrap_or((boundary, count))
    }

    pub fn set_divider_ratio(&mut self, count: usize, boundary: usize, ratio: (usize, usize)) {
        if self.file_panes {
            self.file_dividers.insert((count, boundary), ratio);
        } else {
            self.mirror_divider = Some(ratio);
        }
    }

    pub(super) fn set_current_split(&mut self, open: bool) {
        if !self.file_panes && open == self.buffer.split_side().is_some() {
            return;
        }
        self.file_panes = false;
        if open {
            self.finish_visual(true);
            self.buffer.open_split();
        } else {
            self.buffer.close_split();
        }
        self.reset_pending_input();
    }

    pub fn split_open_files(&mut self) {
        if self.tabs.len() == 1 {
            self.set_current_split(true);
        } else {
            self.file_panes = true;
            self.reset_pending_input();
        }
    }

    pub(crate) fn toggle_file_panes(&mut self) {
        if self.file_panes {
            self.file_panes = false;
            self.reset_pending_input();
        } else if self.tabs.len() == 1 {
            self.browse(BrowserPurpose::Split);
        } else {
            self.split_open_files();
        }
    }

    pub fn select_tab(&mut self, index: usize) {
        if index != self.active && index < self.tabs.len() {
            self.reset_pending_input();
            self.output_jump = None;
            self.active = index;
        }
    }

    pub fn move_active_tab(&mut self, to: usize) -> bool {
        let from = self.active;
        if from == to
            || to >= self.tabs.len()
            || self.diff.is_some()
            || !matches!(self.panel, Panel::Editing)
        {
            return false;
        }
        // Move the document intact, including unsaved edits, views and running jobs.
        // Dividers and viewport positions stay with their screen slots.
        let doc = self.tabs.remove(from);
        self.tabs.insert(to, doc);
        self.active = to;
        let remap = |index: usize| {
            if index == from {
                to
            } else if from < index && index <= to {
                index - 1
            } else if to <= index && index < from {
                index + 1
            } else {
                index
            }
        };
        for doc in &mut self.tabs {
            doc.debug_owner = doc.debug_owner.map(remap);
        }
        if let Some(jump) = &mut self.output_jump {
            jump.owner = remap(jump.owner);
        }
        true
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

    pub fn follow_definition(&mut self, at: usize) {
        if self
            .propertee()
            .and_then(|s| s.symbol_range(self.buffer.text(), at))
            .is_none()
        {
            return;
        }
        if !self.services.action(LspAction::Definition(at)) {
            self.finish_definition(at, None);
        }
    }

    fn jump_to_definition(&mut self, target: usize, range: Range<usize>) {
        self.select_tab(target);
        self.buffer.view.viewport.cursor_when_scrolled = None;
        self.select_source(range.start, range.start);
        self.found = Some(range);
    }

    fn server_definition(&mut self, at: usize, target: actions::Target) -> Option<()> {
        let path = path_key(&target.path);
        let index = self.tabs.iter().position(|doc| {
            doc.services
                .path
                .as_deref()
                .is_some_and(|p| path_key(p) == path)
        });
        let file = if index.is_none() {
            Some(ScriptFile::open(path).ok()?)
        } else {
            None
        };
        let text = if let Some(i) = index {
            let doc = &self.tabs[i];
            if !matches!(doc.panel, Panel::Editing) {
                self.message = "Finish the prompt in the target tab first".into();
                return Some(());
            }
            doc.buffer.text()
        } else {
            file.as_ref()?.original.as_deref()?
        };
        let start = actions::byte_index(text, target.line, target.character)?;
        let end = actions::byte_index(text, target.end_line, target.end_character)?;
        // The extended server resolves unsaved modules. A disk-only server can
        // still return stale offsets, so verify the name against the live text.
        // A link to the module itself selects the empty range at the file start.
        if end != 0 && index.is_some_and(|i| i != self.active && self.tabs[i].dirty()) {
            let source = self.buffer.text();
            let origin = self.propertee()?.symbol_range(source, at)?;
            if text[start..end] != source[origin] {
                return None;
            }
        }
        let index = if let Some(file) = file {
            self.tabs.push(Document::new(file, self.new_tab_mode()));
            self.tabs.len() - 1
        } else {
            index?
        };
        self.jump_to_definition(index, start..end);
        Some(())
    }

    pub(super) fn finish_definition(&mut self, at: usize, target: Option<actions::Target>) {
        if target.and_then(|t| self.server_definition(at, t)).is_some() {
            return;
        }
        let Some(syntax) = self.propertee() else {
            return;
        };
        let source = self.buffer.text();
        if let Some(range) = syntax.local_definition(source, at) {
            if !range.contains(&at) {
                self.jump_to_definition(self.active, range);
            }
            return;
        }
        let Some((name, Some(alias))) = syntax.call_at(source, at) else {
            return;
        };
        let Some(module) = self
            .services
            .path
            .as_deref()
            .and_then(|path| syntax.imported_module(source, path, alias))
        else {
            self.message = format!("Cannot resolve module: {alias}");
            return;
        };
        // The resolver returns the canonical file name. Prefer the live buffer,
        // including any declarations added or moved since the last save.
        let path = PathBuf::from(module.source_id);
        let (target, unopened) = if let Some(index) = self.tabs.iter().position(|doc| {
            doc.file
                .path
                .as_deref()
                .is_some_and(|p| path_key(p) == path)
        }) {
            (index, None)
        } else {
            let file = match ScriptFile::from_bytes(path, module.source.as_bytes()) {
                Ok(file) => file,
                Err(err) => {
                    self.message = err.to_string();
                    return;
                }
            };
            (
                self.tabs.len(),
                Some(Document::new(file, self.new_tab_mode())),
            )
        };
        let doc = unopened.as_ref().unwrap_or_else(|| &self.tabs[target]);
        if !matches!(doc.panel, Panel::Editing) {
            self.message = "Finish the prompt in the target tab first".into();
            return;
        }
        let Some(range) = doc
            .propertee()
            .and_then(|s| s.definition_range(doc.buffer.text(), name))
        else {
            self.message = format!("Function definition not found: {name}");
            return;
        };
        if let Some(doc) = unopened {
            self.tabs.push(doc);
        }
        self.jump_to_definition(target, range);
    }

    pub(super) fn new_tab(&mut self) {
        self.tabs
            .push(Document::new(ScriptFile::default(), self.new_tab_mode()));
        self.select_tab(self.tabs.len() - 1);
    }

    pub(super) fn open_paths(
        &mut self,
        paths: Vec<PathBuf>,
        must_exist: bool,
        purpose: BrowserPurpose,
    ) -> io::Result<()> {
        let Some(first_path) = paths.first() else {
            return Ok(());
        };
        let message = format!("Opened {}", first_path.display());
        let replace_start = self.tabs.len() == 1
            && self.file.path.is_none()
            && self.language_override.is_none()
            && !self.dirty()
            && self.buffer.revision == 0
            && self.buffer.text().is_empty()
            && self.buffer.split_side().is_none()
            && self.buffer.breakpoints.is_empty()
            && self.execution.is_none();
        let mut focus = self.load_tabs(paths, must_exist)?;
        // Splitting a blank document with one file deliberately keeps both panes.
        if replace_start && (purpose != BrowserPurpose::Split || self.tabs.len() > 2) {
            self.tabs.remove(0);
            focus -= 1;
        }
        self.panel = Panel::Editing;
        self.select_tab(focus);
        if purpose == BrowserPurpose::Split {
            self.split_open_files();
        }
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
        editor.open_paths(paths, false, BrowserPurpose::Open)?;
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
        let diff = self.diff.take().map(Box::new);
        self.finish(Action::Quit {
            remaining: dirty,
            active: self.active,
            first_file_pane: self.first_file_pane,
            diff,
        });
    }

    pub(super) fn finish(&mut self, action: Action) {
        match action {
            Action::Close if self.tabs.len() > 1 => {
                if let Some(path) = self.file.path.clone() {
                    self.sync_module_breakpoints(&path, &Default::default());
                }
                let closed = self.active;
                let owner = self.execution_tab();
                self.output_jump = None;
                self.tabs.remove(closed);
                let after_close = |index: usize| match index.cmp(&closed) {
                    std::cmp::Ordering::Equal => None,
                    std::cmp::Ordering::Greater => Some(index - 1),
                    std::cmp::Ordering::Less => Some(index),
                };
                for doc in &mut self.tabs {
                    doc.debug_owner = doc.debug_owner.and_then(after_close);
                }
                self.active = after_close(owner).unwrap_or_else(|| closed.min(self.tabs.len() - 1));
                if self.tabs.len() == 1 {
                    self.file_panes = false;
                }
            }
            Action::Close => self.quit = true,
            Action::Quit {
                mut remaining,
                active,
                first_file_pane,
                diff,
            } => {
                if let Some(index) = remaining.pop() {
                    self.select_tab(index);
                    self.panel = Panel::Confirm(Action::Quit {
                        remaining,
                        active,
                        first_file_pane,
                        diff,
                    });
                } else {
                    // Prompts can move the focus and scroll the visible group of panes.
                    self.active = active;
                    self.first_file_pane = first_file_pane;
                    self.diff = diff.map(|d| *d);
                    self.quit = true;
                }
            }
        }
    }

    pub fn body_rows(&self, height: u16) -> Range<usize> {
        let tabs = self.tabs.len() > 1
            && height >= 4
            && !matches!(self.panel, Panel::Browser(_) | Panel::Help);
        usize::from(tabs)..usize::from(height.saturating_sub(2))
    }
}
