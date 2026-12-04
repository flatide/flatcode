use super::{highlighted_text, CellPosition, Update};
use crate::buffer::grapheme_at_column;
use crate::execution::{Execution, OutputHistory, Tab};
use std::io::{self, Write};
use std::ops::Range;
use std::sync::Arc;

// A hit covers a whole grapheme, including either cell of a wide character.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    line: usize,
    start: usize,
    end: usize,
}

fn hit(lines: &OutputHistory, row: usize, column: usize) -> Option<Position> {
    let (line, span) = lines.segment(row)?;
    let bytes = grapheme_at_column(&lines[line][span.clone()], column);
    Some(Position {
        line,
        start: span.start + bytes.start,
        end: span.start + bytes.end,
    })
}

pub(super) struct OutputSelection {
    lines: Arc<OutputHistory>,
    pane: Range<usize>,
    width: u16,
    first: usize,
    down: CellPosition,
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
        let anchor = hit(&run.output, row, usize::from(col))?;
        Some(Self {
            lines: Arc::clone(&run.output),
            pane: pane.clone(),
            width,
            first,
            down: at,
            anchor,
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
        hit(&self.lines, index, usize::from(col.min(self.width - 1))).unwrap_or_else(|| {
            let line = self.lines.len() - 1;
            let end = self.lines[line].len();
            Position {
                line,
                start: end,
                end,
            }
        })
    }

    pub fn extend(&mut self, at: CellPosition) {
        self.head = Some(self.position(at));
    }

    pub fn scroll(&mut self, at: CellPosition, delta: isize) -> bool {
        if !(self.pane.start + 1..self.pane.end).contains(&usize::from(at.0)) || at.1 >= self.width
        {
            return false;
        }
        let last = self.lines.rows.saturating_sub(self.pane.len() - 1);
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
        if !(first.line..=last.line).contains(&row) {
            return 0..0;
        }
        let line = &self.lines[row];
        let start = if row == first.line { first.start } else { 0 };
        let end = if row == last.line {
            last.end
        } else {
            line.len() + 1
        };
        start..end
    }

    pub fn draw_row(&self, out: &mut impl Write, offset: usize) -> io::Result<()> {
        let row = self.first + offset;
        if let Some((index, span)) = self.lines.segment(row) {
            let line = &self.lines[index];
            let selected = self.selected_bytes(index);
            // Only a real newline gets a selectable cell after the text.
            let end = span.end + usize::from(span.end == line.len());
            let highlight = selected.start.saturating_sub(span.start)
                ..selected.end.min(end).saturating_sub(span.start);
            highlighted_text(out, &line[span], 0, usize::from(self.width), highlight)?;
        }
        Ok(())
    }

    pub fn copy(&self) -> Option<Update> {
        let head = self.head?;
        let mut text = String::new();
        let mut image = None;
        for row in self.anchor.line.min(head.line)..=self.anchor.line.max(head.line) {
            let line = &self.lines[row];
            let bytes = self.selected_bytes(row);
            let selected = &line[bytes.start..bytes.end.min(line.len())];
            if self.anchor.line == head.line {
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
        if self.head.is_some() || at != self.down {
            self.extend(at);
        } else if self.open_on_click
            && (self.pane.start + 1..self.pane.end).contains(&usize::from(at.0))
            && at.1 < self.width
        {
            let line = &self.lines[self.anchor.line];
            if self.anchor.start == self.anchor.end {
                return Update::Redraw;
            }
            let byte = self.anchor.start;
            if let Some(path) = crate::image_viewer::path_at(line, byte) {
                return Update::OpenImage(path.to_owned());
            }
        }
        self.copy().unwrap_or(Update::Redraw)
    }
}
