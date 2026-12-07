use super::{BrowserPurpose, Editor, Mode, Panel};
use crate::diff::Diff;
use crate::file::ScriptFile;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use std::io;
use std::path::PathBuf;

impl Editor {
    pub fn from_diff_paths(mode: Mode, paths: [PathBuf; 2]) -> io::Result<Self> {
        let mut editor = Self::new(ScriptFile::default(), mode);
        editor.open_paths(paths.into(), true, BrowserPurpose::Open)?;
        editor.show_diff(editor.tabs.len() - 1);
        Ok(editor)
    }

    fn show_diff(&mut self, right: usize) {
        self.reset_pending_input();
        self.panel = Panel::Editing;
        self.diff = Some(Diff::new(
            &self.buffer,
            &self.tabs[right].buffer,
            right,
            Diff::page(self.size.1),
        ));
    }

    pub(super) fn start_diff(&mut self) {
        if self.tabs.len() == 1 {
            self.browse(BrowserPurpose::Compare);
        } else {
            self.show_diff((self.active + 1) % self.tabs.len());
        }
    }

    pub(super) fn compare_path(&mut self, path: PathBuf) -> io::Result<()> {
        let right = self.load_tabs(vec![path], true)?;
        self.show_diff(right);
        Ok(())
    }

    fn cycle_comparison(&mut self, right: usize, forward: bool) {
        let count = self.tabs.len();
        let step = if forward { 1 } else { count - 1 };
        let mut next = (right + step) % count;
        if next == self.active {
            next = (next + step) % count;
        }
        if next != right {
            self.show_diff(next);
        }
    }

    pub(super) fn handle_diff(&mut self, event: Event, page: usize) {
        let Some(diff) = &mut self.diff else { return };
        let key = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            Event::Mouse(mouse) => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => diff.scroll(-3, page),
                    MouseEventKind::ScrollDown => diff.scroll(3, page),
                    MouseEventKind::ScrollLeft => diff.pan(-4, self.size.0, self.show_line_numbers),
                    MouseEventKind::ScrollRight => diff.pan(4, self.size.0, self.show_line_numbers),
                    _ => {}
                }
                return;
            }
            _ => return,
        };
        if key.modifiers == KeyModifiers::CONTROL {
            match key.code {
                KeyCode::Char('d') => self.diff = None,
                KeyCode::Char('q') => {
                    self.diff = None;
                    self.quit_all();
                }
                _ => {}
            }
            return;
        }
        if !key.modifiers.difference(KeyModifiers::SHIFT).is_empty() {
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.diff = None,
            KeyCode::Tab | KeyCode::BackTab => {
                let right = diff.right_tab;
                self.cycle_comparison(right, key.code == KeyCode::Tab && key.modifiers.is_empty());
            }
            KeyCode::Char('n') => diff.jump(!key.modifiers.contains(KeyModifiers::SHIFT), page),
            KeyCode::Char('N') => diff.jump(false, page),
            KeyCode::Up | KeyCode::Char('k') => diff.move_to(diff.cursor.saturating_sub(1), page),
            KeyCode::Down | KeyCode::Char('j') => diff.move_to(diff.cursor + 1, page),
            KeyCode::PageUp => diff.scroll(-(page as isize), page),
            KeyCode::PageDown => diff.scroll(page as isize, page),
            KeyCode::Home => diff.move_to(0, page),
            KeyCode::End => diff.move_to(diff.rows.len(), page),
            KeyCode::Left | KeyCode::Char('h') => diff.pan(-4, self.size.0, self.show_line_numbers),
            KeyCode::Right | KeyCode::Char('l') => diff.pan(4, self.size.0, self.show_line_numbers),
            _ => {}
        }
    }
}
