use super::{highlighted_text, CellPosition, Update};
use crate::buffer::grapheme_at_column;
use crate::execution::{Execution, Tab};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::ops::Range;
use std::sync::Arc;

// Positions in the frozen output history use logical rows and display columns.
type Position = (usize, usize);

pub(super) struct OutputSelection {
    lines: Arc<VecDeque<String>>,
    pane: Range<usize>,
    width: u16,
    first: usize,
    left: usize,
    anchor: Position,
    head: Option<Position>,
    open_on_click: bool,
}

impl OutputSelection {
    pub fn begin(
        run: &Execution,
        pane: &Range<usize>,
        width: u16,
        at: CellPosition,
        open_on_click: bool,
    ) -> Option<Self> {
        let (row, col) = at;
        let body = pane.start + 1..pane.end;
        if run.tab != Tab::Output || !body.contains(&usize::from(row)) || col >= width {
            return None;
        }
        let first = run.first_row(body.len());
        let row = first + usize::from(row) - body.start;
        run.output.get(row)?;
        Some(Self {
            lines: Arc::clone(&run.output),
            pane: pane.clone(),
            width,
            first,
            left: run.left,
            anchor: (row, run.left + usize::from(col)),
            head: None,
            open_on_click,
        })
    }

    pub fn fits(&self, pane: &Range<usize>, width: u16) -> bool {
        self.pane == *pane && self.width == width
    }

    fn position(&self, (row, col): CellPosition) -> Position {
        let row = usize::from(row).clamp(self.pane.start + 1, self.pane.end - 1);
        let index = self.first + row - (self.pane.start + 1);
        if index >= self.lines.len() {
            return (self.lines.len() - 1, usize::MAX);
        }
        (index, self.left + usize::from(col.min(self.width - 1)))
    }

    pub fn extend(&mut self, at: CellPosition) {
        self.head = Some(self.position(at));
    }

    pub fn scroll(&mut self, at: CellPosition, delta: isize) -> bool {
        if !(self.pane.start + 1..self.pane.end).contains(&usize::from(at.0)) || at.1 >= self.width
        {
            return false;
        }
        let last = self.lines.len().saturating_sub(self.pane.len() - 1);
        let first = self.first.saturating_add_signed(delta).min(last);
        if self.first == first {
            return false;
        }
        self.first = first;
        self.extend(at);
        true
    }

    fn selected_bytes(&self, row: usize) -> Range<usize> {
        let Some(head) = self.head else { return 0..0 };
        let (first, last) = (self.anchor.min(head), self.anchor.max(head));
        if !(first.0..=last.0).contains(&row) {
            return 0..0;
        }
        let line = &self.lines[row];
        let start = if row == first.0 {
            grapheme_at_column(line, first.1).start
        } else {
            0
        };
        let end = if row == last.0 {
            grapheme_at_column(line, last.1).end
        } else {
            line.len() + 1
        };
        start..end
    }

    pub fn draw_row(&self, out: &mut impl Write, offset: usize) -> io::Result<()> {
        let row = self.first + offset;
        if let Some(line) = self.lines.get(row) {
            highlighted_text(
                out,
                line,
                self.left,
                usize::from(self.width),
                self.selected_bytes(row),
            )?;
        }
        Ok(())
    }

    pub fn copy(&self) -> Option<Update> {
        let head = self.head?;
        let mut text = String::new();
        let mut image = None;
        for row in self.anchor.0.min(head.0)..=self.anchor.0.max(head.0) {
            let line = &self.lines[row];
            let bytes = self.selected_bytes(row);
            let selected = &line[bytes.start..bytes.end.min(line.len())];
            if self.anchor.0 == head.0 {
                image = crate::image_viewer::selected_path(selected).map(ToOwned::to_owned);
            }
            text.extend(selected.chars().map(|ch| {
                if ch.is_control() && ch != '\t' {
                    '�'
                } else {
                    ch
                }
            }));
            if bytes.end > line.len() {
                text.push('\n');
            }
        }
        (!text.is_empty()).then_some(Update::Copy {
            text,
            pane: "Output",
            image,
        })
    }

    pub fn hint(&self) -> &'static str {
        if self.open_on_click && self.head.is_none() {
            "Release on image to open   Drag to copy   Esc Cancel"
        } else {
            "Release to copy   Esc Cancel"
        }
    }

    pub fn release(&mut self, at: CellPosition) -> Update {
        if self.head.is_some() || self.position(at) != self.anchor {
            self.extend(at);
        } else if self.open_on_click
            && (self.pane.start + 1..self.pane.end).contains(&usize::from(at.0))
            && at.1 < self.width
        {
            let line = &self.lines[self.anchor.0];
            let byte = grapheme_at_column(line, self.anchor.1).start;
            if let Some(path) = crate::image_viewer::path_at(line, byte) {
                return Update::OpenImage(path.to_owned());
            }
        }
        self.copy().unwrap_or(Update::Redraw)
    }
}
