use super::{glyph, CellPosition};
use crate::buffer::{cell_width, Buffer, BufferView, Side};
use crate::editor::Document;
use crate::execution::{Execution, State};
use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{
    Attribute, Color, Print, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use std::io::{self, Write};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

pub(super) struct SourceLayout {
    pub rows: Range<usize>,
    first: SourcePane,
    second: Option<SourcePane>,
}

#[derive(Clone, Copy)]
pub(super) struct SourcePane {
    pub side: Side,
    pub x: usize,
    pub width: usize,
    gutter: usize,
}

impl SourceLayout {
    pub fn new(buffer: &Buffer, width: usize, rows: Range<usize>) -> Self {
        let digits = buffer.rows().to_string().len();
        let pane = |side, x, width| SourcePane {
            side,
            x,
            width,
            gutter: if width >= digits + 8 { digits + 2 } else { 0 },
        };
        if buffer.split_side().is_some() && width >= 3 {
            let divider = (width - 1) / 2;
            Self {
                rows,
                first: pane(Side::Left, 0, divider),
                second: Some(pane(Side::Right, divider + 1, width - divider - 1)),
            }
        } else {
            Self {
                rows,
                first: pane(buffer.split_side().unwrap_or(Side::Left), 0, width),
                second: None,
            }
        }
    }

    fn panes(&self) -> impl Iterator<Item = SourcePane> {
        std::iter::once(self.first).chain(self.second)
    }

    pub fn active(&self, buffer: &Buffer) -> SourcePane {
        self.second
            .filter(|pane| Some(pane.side) == buffer.split_side())
            .unwrap_or(self.first)
    }

    pub fn hit(&self, x: u16) -> Option<SourcePane> {
        self.panes()
            .find(|pane| (pane.x..pane.x + pane.width).contains(&usize::from(x)))
    }

    pub fn follow(&self, buffer: &mut Buffer) {
        // Keep the reference pane anchored when the terminal or lower panels resize.
        let height = self.rows.len();
        let pane = self.active(buffer);
        if height == 0 || pane.width == 0 {
            return;
        }
        let cursor = buffer.cursor();
        let row = buffer.row();
        let col = buffer.column();
        let available = pane.width - pane.gutter;
        let caret_width = buffer
            .line(row)
            .get(cursor - buffer.start(row)..)
            .and_then(|tail| tail.graphemes(true).next())
            .map_or(1, |g| cell_width(g, col));
        let last = buffer.rows().saturating_sub(height);
        let viewport = &mut buffer.view.viewport;
        if viewport.cursor_when_scrolled == Some(cursor) {
            viewport.top = viewport.top.min(last);
        } else {
            viewport.cursor_when_scrolled = None;
            viewport.top = viewport.top.min(row).max((row + 1).saturating_sub(height));
        }
        viewport.left = viewport
            .left
            .min(col)
            .max((col + caret_width.min(available)).saturating_sub(available));
    }

    pub fn draw_row(
        &self,
        out: &mut impl Write,
        e: &Document,
        y: usize,
        run: Option<&Execution>,
        colors: bool,
    ) -> io::Result<()> {
        let row = y - self.rows.start;
        self.first.draw_row(out, e, row, run, colors)?;
        if let Some(right) = self.second {
            queue!(
                out,
                SetAttribute(Attribute::Reset),
                MoveTo((right.x - 1) as u16, y as u16),
                Print("│"),
                MoveTo(right.x as u16, y as u16)
            )?;
            right.draw_row(out, e, row, run, colors)?;
        }
        Ok(())
    }
}

impl SourcePane {
    pub fn cursor(
        &self,
        view: &BufferView,
        row: usize,
        column: usize,
        rows: &Range<usize>,
    ) -> Option<(usize, usize)> {
        let y = row.checked_sub(view.viewport.top)?;
        let col = column.checked_sub(view.viewport.left)?;
        (y < rows.len() && col < self.width - self.gutter)
            .then_some((self.x + self.gutter + col, rows.start + y))
    }

    pub fn offset(&self, buffer: &Buffer, cell: CellPosition, rows: &Range<usize>) -> usize {
        let viewport = &buffer.view_on(self.side).viewport;
        let row = viewport.top
            + usize::from(cell.0)
                .saturating_sub(rows.start)
                .min(rows.len().saturating_sub(1));
        if row >= buffer.rows() {
            return buffer.text().len();
        }
        let col = usize::from(cell.1)
            .saturating_sub(self.x)
            .min(self.width.saturating_sub(1));
        if col < self.gutter {
            buffer.start(row)
        } else {
            buffer.offset_at_column(row, viewport.left + col - self.gutter)
        }
    }

    fn draw_row(
        &self,
        out: &mut impl Write,
        e: &Document,
        y: usize,
        run: Option<&Execution>,
        colors: bool,
    ) -> io::Result<()> {
        let b = &e.buffer;
        let view = b.view_on(self.side);
        let row = view.viewport.top + y;
        if row >= b.rows() {
            return Ok(());
        }
        let marked = run
            .and_then(Execution::entry_location)
            .is_some_and(|p| p.line as usize == row + 1);
        let failed = marked && run.is_some_and(|r| matches!(r.state, State::Failed(_)));
        if self.gutter > 0 {
            if colors {
                queue!(
                    out,
                    SetForegroundColor(if e.syntax.is_none() {
                        Color::White
                    } else if b.row_at(view.cursor()) == row {
                        Color::Cyan
                    } else {
                        Color::DarkGrey
                    })
                )?;
            }
            let bp = if b.breakpoints.contains(&((row + 1) as u32)) {
                '*'
            } else {
                ' '
            };
            let pointer = if failed {
                '!'
            } else if marked {
                '>'
            } else {
                ' '
            };
            if marked {
                queue!(out, SetAttribute(Attribute::Reverse))?;
            }
            write!(
                out,
                "{:>digits$}{bp}{pointer}",
                row + 1,
                digits = self.gutter - 2
            )?;
            queue!(out, SetAttribute(Attribute::Reset))?;
        }
        let background = (colors && e.syntax.is_some() && marked).then_some(if failed {
            Color::DarkRed
        } else {
            Color::DarkBlue
        });
        self.code_line(out, e, row, colors, background)
    }

    fn code_line(
        &self,
        out: &mut impl Write,
        e: &Document,
        row: usize,
        colors: bool,
        background: Option<Color>,
    ) -> io::Result<()> {
        let start = e.buffer.start(row);
        let spans = e
            .syntax
            .as_ref()
            .filter(|_| colors)
            .map_or(&[][..], |s| s.tokens.as_slice());
        let base_color = if colors && e.syntax.is_none() {
            Color::White
        } else {
            Color::Reset
        };
        let mut token = spans.partition_point(|t| t.piece.end <= start);
        let view = e.buffer.view_on(self.side);
        let selection = view.selection(&e.buffer).or_else(|| e.found.clone());
        let mut previous = (Color::Reset, false);
        let right = view.viewport.left + (self.width - self.gutter);
        let mut col = 0;
        if let Some(bg) = background {
            queue!(out, SetBackgroundColor(bg))?;
        }
        for (byte, g) in e.buffer.line(row).grapheme_indices(true) {
            if col >= right {
                break;
            }
            let size = cell_width(g, col);
            let next = col + size;
            let visible = next.min(right).saturating_sub(col.max(view.viewport.left));
            if visible > 0 {
                let at = start + byte;
                while spans.get(token).is_some_and(|t| t.piece.end <= at) {
                    token += 1;
                }
                let color = spans.get(token).map_or(base_color, |t| t.color);
                let selected = selection.as_ref().is_some_and(|r| r.contains(&at));
                if (color, selected) != previous {
                    queue!(
                        out,
                        SetAttribute(Attribute::Reset),
                        SetForegroundColor(color)
                    )?;
                    if let Some(bg) = background {
                        queue!(out, SetBackgroundColor(bg))?;
                    }
                    if selected {
                        queue!(out, SetAttribute(Attribute::Reverse))?;
                    }
                    previous = (color, selected);
                }
                glyph(out, g, size, visible)?;
            }
            col = next;
        }
        if col >= view.viewport.left
            && col < right
            && selection.is_some_and(|r| r.contains(&e.buffer.end(row)))
        {
            queue!(out, SetAttribute(Attribute::Reverse), Print(" "))?;
        }
        Ok(())
    }
}
