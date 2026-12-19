use super::{text, Editor, KeyCode, Language, MouseButton, MouseEvent, MouseEventKind};
use crate::editor::{FileAction, FileMenu};
use crate::file::Encoding;
use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{Attribute, SetAttribute};
use std::io::{self, Write};
use std::ops::Range;

// Both labels are ASCII. Use the same cell ranges for drawing and mouse clicks.
pub(super) struct StatusTail {
    pub text: String,
    file_type: Range<usize>,
    encoding: Range<usize>,
}

impl StatusTail {
    pub fn action_at(&self, x: usize) -> Option<FileAction> {
        if self.file_type.contains(&x) {
            Some(FileAction::FileType)
        } else if self.encoding.contains(&x) {
            Some(FileAction::Encoding)
        } else {
            None
        }
    }
}

pub(super) fn status_tail(e: &Editor, width: usize, col: usize) -> StatusTail {
    let position = if width >= 32 {
        format!("  Ln {}  Col {} ", e.buffer.row() + 1, col + 1)
    } else {
        String::new()
    };
    let end = width.saturating_sub(position.len());
    if end < 24
        || (end < 42 && e.file.path.is_some())
        || e.shell_focused()
        || e.focused_execution().is_some()
    {
        return StatusTail {
            text: position,
            file_type: 0..0,
            encoding: 0..0,
        };
    }
    let label = format!(" [{}]", e.language().name());
    let split = end - label.len();
    let encoding = if end >= 42 {
        format!(" [{}]", e.file.encoding.name())
    } else {
        String::new()
    };
    StatusTail {
        file_type: split + 1..end,
        encoding: (split - encoding.len() + 1).min(split)..split,
        text: format!("{encoding}{label}{position}"),
    }
}

pub(super) struct Menu {
    prompt: FileMenu,
    first: usize,
    rows: Range<usize>,
    left: usize,
}

impl Menu {
    pub(super) fn new(prompt: FileMenu, width: usize, body: &Range<usize>) -> Self {
        let count = body.len().min(prompt.count());
        let first = (prompt.selected + 1).saturating_sub(count);
        Self {
            prompt,
            first,
            rows: body.end - count..body.end,
            left: width.saturating_sub(24),
        }
    }

    pub(super) fn mouse_key(&self, mouse: MouseEvent) -> Option<KeyCode> {
        let row = usize::from(mouse.row);
        Some(match mouse.kind {
            MouseEventKind::ScrollUp => KeyCode::Up,
            MouseEventKind::ScrollDown => KeyCode::Down,
            MouseEventKind::Down(MouseButton::Left)
                if self.rows.contains(&row) && usize::from(mouse.column) >= self.left =>
            {
                KeyCode::Char(self.prompt.digit(self.first + row - self.rows.start))
            }
            MouseEventKind::Down(_) => KeyCode::Esc,
            _ => return None,
        })
    }

    pub(super) fn draw(&self, out: &mut impl Write, width: usize) -> io::Result<()> {
        let encoding = self.prompt.is_encoding();
        let name = |index: usize| {
            if encoding {
                Encoding::CHOICES[index].name()
            } else {
                Language::CHOICES[index].map_or("Auto", Language::name)
            }
        };
        let title = match self.prompt.action {
            FileAction::FileType => "File type",
            FileAction::Encoding => "Encoding on save  r Decode again",
            FileAction::Decode => "Decode original  r Save encoding",
            FileAction::Format => "File type for formatting",
            FileAction::Check => "File type for syntax check",
        };
        let hint = format!(
            "{title}  {} {}   ↑/↓   Enter/Click   {}–{}   Esc Cancel",
            self.prompt.digit(self.prompt.selected),
            name(self.prompt.selected),
            self.prompt.digit(0),
            self.prompt.digit(self.prompt.count() - 1)
        );
        text(out, &hint, 0, width)?;
        for (offset, y) in self.rows.clone().enumerate() {
            let index = self.first + offset;
            let selected = index == self.prompt.selected;
            let marker = if selected { '>' } else { ' ' };
            let mut line = format!(" {marker} {}  {:11}", self.prompt.digit(index), name(index));
            if !encoding {
                if let Some(language) = Language::CHOICES[index] {
                    line.push_str(&format!(" .{}", language.extension()));
                }
            }
            queue!(
                out,
                MoveTo(self.left as u16, y as u16),
                SetAttribute(if selected {
                    Attribute::Bold
                } else {
                    Attribute::Reverse
                })
            )?;
            let used = text(out, &line, 0, width - self.left)?;
            write!(out, "{:pad$}", "", pad = width - self.left - used)?;
            queue!(out, SetAttribute(Attribute::Reset))?;
        }
        Ok(())
    }
}
