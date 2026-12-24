use super::{clear_row, draw_tab, glyph, CellPosition};
use crate::buffer::{cell_width, Buffer, Side, WrappedLines};
use crate::editor::{Document, Editor};
use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{
    Attribute, Color, Print, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use std::io::{self, Write};
use std::ops::Range;
use std::rc::Rc;
use unicode_segmentation::UnicodeSegmentation;

const MIN_PANE_WIDTH: usize = 12;

pub(super) struct SourceLayout {
    minimum: usize,
    spare: usize,
    pub rows: Range<usize>,
    pub(super) panes: Vec<SourcePane>,
    focused: usize,
}

pub(super) struct SourcePane {
    pub tab: usize,
    pub side: Side,
    pub x: usize,
    pub width: usize,
    gutter: usize,
    marker: Option<(u32, bool)>,
    wrapped: Option<Rc<WrappedLines>>,
}

impl SourceLayout {
    pub fn new(editor: &mut Editor, width: usize, rows: Range<usize>) -> Self {
        let active = editor.active_tab();
        let side = editor.buffer.split_side();
        let mirror = !editor.file_panes && side.is_some() && width >= 3;
        let (count, focused) = if editor.file_panes {
            // Keep visible files stationary when clicked; slide only to reveal an offscreen tab.
            let capacity = ((width + 1) / (MIN_PANE_WIDTH + 1)).max(1);
            let count = capacity.min(editor.tabs().len());
            let first = (active + 1).saturating_sub(count);
            let last = active.min(editor.tabs().len() - count);
            editor.first_file_pane = editor.first_file_pane.clamp(first, last);
            (count, active - editor.first_file_pane)
        } else if mirror {
            (2, usize::from(side == Some(Side::Right)))
        } else {
            (1, 0)
        };
        let available = width - (count - 1);
        let minimum = MIN_PANE_WIDTH.min(available / count);
        let spare = available - minimum * count;
        let edge = |boundary| {
            let (n, d) = editor.divider_ratio(count, boundary);
            minimum * boundary + spare * n / d
        };
        let panes = (0..count)
            .map(|i| {
                let tab = if editor.file_panes {
                    editor.first_file_pane + i
                } else {
                    active
                };
                let document = &editor.tabs()[tab];
                let buffer = &document.buffer;
                let side = if mirror {
                    if i == 0 {
                        Side::Left
                    } else {
                        Side::Right
                    }
                } else {
                    buffer.split_side().unwrap_or(Side::Left)
                };
                let start = edge(i);
                let width = edge(i + 1) - start;
                let marker = editor
                    .source_location(tab)
                    .map(|(at, failed)| (at.line, failed));
                let gutter = if editor.show_line_numbers {
                    let digits = buffer.rows().to_string().len();
                    if width >= digits + 8 {
                        digits + 2
                    } else {
                        0
                    }
                } else if width > 2 && (!buffer.breakpoints.is_empty() || marker.is_some()) {
                    2
                } else {
                    0
                };
                SourcePane {
                    tab,
                    side,
                    x: start + i,
                    width,
                    gutter,
                    marker,
                    wrapped: (editor.wrap_source && width > gutter)
                        .then(|| buffer.wrapped_lines(width - gutter)),
                }
            })
            .collect();
        Self {
            minimum,
            spare,
            rows,
            panes,
            focused,
        }
    }

    pub fn active(&self) -> &SourcePane {
        &self.panes[self.focused]
    }

    pub fn hit(&self, x: u16) -> Option<&SourcePane> {
        self.panes
            .iter()
            .find(|pane| (pane.x..pane.x + pane.width).contains(&usize::from(x)))
    }

    pub fn divider_at(&self, x: u16) -> Option<usize> {
        self.panes
            .iter()
            .position(|pane| pane.x == usize::from(x) + 1)
    }

    pub fn keyboard_divider(&self) -> Option<usize> {
        (self.panes.len() > 1).then(|| (self.focused + 1).min(self.panes.len() - 1))
    }

    pub fn divider_column(&self, boundary: usize) -> usize {
        self.panes[boundary].x - 1
    }

    pub fn count(&self) -> usize {
        self.panes.len()
    }

    pub fn move_divider(&self, editor: &mut Editor, boundary: usize, column: usize) {
        let count = self.count();
        if self.spare == 0 {
            return;
        }
        let base = boundary * self.minimum + boundary - 1;
        let requested = column.saturating_sub(base);
        let previous = editor.divider_ratio(count, boundary - 1);
        let next = editor.divider_ratio(count, boundary + 1);
        // At a shared pixel, use the neighbor's exact fraction so dividers stay
        // ordered when the terminal grows again.
        let ratio = if requested <= self.spare * previous.0 / previous.1 {
            previous
        } else if requested >= self.spare * next.0 / next.1 {
            next
        } else {
            (requested, self.spare)
        };
        editor.set_divider_ratio(count, boundary, ratio);
    }

    pub fn follow(&self, buffer: &mut Buffer, col: usize) {
        // Keep the reference pane anchored when the terminal or lower panels resize.
        let height = self.rows.len();
        let pane = self.active();
        if height == 0 || pane.width == 0 {
            return;
        }
        let cursor = buffer.cursor();
        let row = buffer.row();
        let available = pane.width - pane.gutter;
        if let Some(lines) = &pane.wrapped {
            let caret = lines.index(cursor);
            let top = pane.top(buffer);
            let top = if buffer.view.viewport.cursor_when_scrolled == Some(cursor) {
                top.min(lines.len().saturating_sub(height))
            } else {
                buffer.view.viewport.cursor_when_scrolled = None;
                top.min(caret).max((caret + 1).saturating_sub(height))
            };
            pane.set_top(buffer, top);
            buffer.view.viewport.left = 0;
            return;
        }
        buffer.view.viewport.wrap_offset = 0;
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

    pub fn draw_file_tabs(&self, out: &mut impl Write, editor: &Editor) -> io::Result<()> {
        clear_row(out, 0)?;
        for pane in &self.panes {
            pane.start_column(out, 0)?;
            draw_tab(out, editor, pane.tab, pane.width)?;
        }
        Ok(())
    }

    pub fn draw_row(
        &self,
        out: &mut impl Write,
        editor: &Editor,
        y: usize,
        colors: bool,
        matching: Option<usize>,
    ) -> io::Result<()> {
        let row = y - self.rows.start;
        for pane in &self.panes {
            pane.start_column(out, y)?;
            pane.draw_row(out, editor, row, colors, matching)?;
        }
        Ok(())
    }
}

impl SourcePane {
    pub(super) fn start_column(&self, out: &mut impl Write, y: usize) -> io::Result<()> {
        if self.x > 0 {
            queue!(
                out,
                SetAttribute(Attribute::Reset),
                MoveTo((self.x - 1) as u16, y as u16),
                Print("│"),
                MoveTo(self.x as u16, y as u16)
            )?;
        }
        Ok(())
    }

    pub fn wrap_width(&self) -> Option<usize> {
        self.wrapped.as_ref().map(|_| self.width - self.gutter)
    }

    pub(super) fn top(&self, buffer: &Buffer) -> usize {
        let viewport = &buffer.view_on(self.side).viewport;
        let row = viewport.top.min(buffer.rows() - 1);
        self.wrapped.as_ref().map_or(row, |lines| {
            lines.index((buffer.start(row) + viewport.wrap_offset).min(buffer.end(row)))
        })
    }

    pub(super) fn screen_line(&self, buffer: &Buffer, at: usize) -> usize {
        self.wrapped
            .as_ref()
            .map_or_else(|| buffer.row_at(at), |lines| lines.index(at))
    }

    fn set_top(&self, buffer: &mut Buffer, top: usize) {
        let (row, offset) = self.wrapped.as_ref().map_or((top, 0), |lines| {
            let line = lines.line(top);
            (line.row, line.start - buffer.start(line.row))
        });
        let viewport = &mut buffer.view_on_mut(self.side).viewport;
        viewport.top = row;
        viewport.wrap_offset = offset;
    }

    pub fn scroll(&self, buffer: &mut Buffer, delta: isize, height: usize) -> bool {
        let count = self
            .wrapped
            .as_ref()
            .map_or(buffer.rows(), |lines| lines.len());
        let top = self.top(buffer);
        let next = top
            .saturating_add_signed(delta)
            .min(count.saturating_sub(height.max(1)));
        if next == top {
            return false;
        }
        self.set_top(buffer, next);
        true
    }

    pub fn position(
        &self,
        buffer: &Buffer,
        at: usize,
        column: usize,
        rows: &Range<usize>,
    ) -> Option<(usize, usize)> {
        let (row, x) = if let Some(lines) = &self.wrapped {
            let row = lines.index(at);
            // At an exactly full line end, keep the insertion caret inside this pane.
            (
                row,
                (column - lines.line(row).column).min(self.width - self.gutter - 1),
            )
        } else {
            (
                buffer.row_at(at),
                column.checked_sub(buffer.view.viewport.left)?,
            )
        };
        let y = row.checked_sub(self.top(buffer))?;
        (y < rows.len() && x < self.width - self.gutter)
            .then_some((self.x + self.gutter + x, rows.start + y))
    }

    // A click in the gutter or past the text still places the caret, but it
    // must not select a word or follow a call at the nearest text offset.
    pub fn hit(&self, buffer: &Buffer, cell: CellPosition, rows: &Range<usize>) -> (usize, bool) {
        let row = self.top(buffer)
            + usize::from(cell.0)
                .saturating_sub(rows.start)
                .min(rows.len().saturating_sub(1));
        let col = usize::from(cell.1)
            .saturating_sub(self.x)
            .min(self.width.saturating_sub(1));
        if let Some(lines) = &self.wrapped {
            if row >= lines.len() {
                return (buffer.text().len(), false);
            }
            let at = lines.offset(buffer, row, col.saturating_sub(self.gutter));
            return (at, col >= self.gutter && at < lines.bytes(buffer, row).end);
        }
        if row >= buffer.rows() {
            return (buffer.text().len(), false);
        }
        if col < self.gutter {
            (buffer.start(row), false)
        } else {
            let at = buffer.offset_at_column(
                row,
                buffer.view_on(self.side).viewport.left + col - self.gutter,
            );
            (at, at < buffer.end(row))
        }
    }

    pub fn drag_offset(
        &self,
        buffer: &Buffer,
        cell: CellPosition,
        rows: &Range<usize>,
        anchor: usize,
    ) -> usize {
        let (head, _) = self.hit(buffer, cell, rows);
        // The gutter belongs to the whole numbered line, even beside a soft wrap.
        if head < anchor && self.gutter > 0 && usize::from(cell.1) < self.x + self.gutter {
            buffer.start(buffer.row_at(head))
        } else {
            head
        }
    }

    fn draw_gutter(
        &self,
        out: &mut impl Write,
        e: &Document,
        row: usize,
        continuation: bool,
        colors: bool,
    ) -> io::Result<Option<Color>> {
        let b = &e.buffer;
        let marked = self
            .marker
            .is_some_and(|(line, _)| line as usize == row + 1);
        let failed = marked && matches!(self.marker, Some((_, true)));
        if continuation {
            write!(out, "{:width$}", "", width = self.gutter)?;
        } else if self.gutter > 0 {
            if colors {
                queue!(
                    out,
                    SetForegroundColor(if e.syntax.is_none() {
                        Color::White
                    } else if b.row_at(b.view_on(self.side).cursor()) == row {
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
            if self.gutter > 2 {
                write!(out, "{:>digits$}", row + 1, digits = self.gutter - 2)?;
            }
            write!(out, "{bp}{pointer}")?;
            queue!(out, SetAttribute(Attribute::Reset))?;
        }
        Ok(
            (colors && e.syntax.is_some() && marked).then_some(if failed {
                Color::DarkRed
            } else {
                Color::DarkBlue
            }),
        )
    }

    pub(super) fn draw_row(
        &self,
        out: &mut impl Write,
        editor: &Editor,
        y: usize,
        colors: bool,
        matching: Option<usize>,
    ) -> io::Result<()> {
        let matching = matching.filter(|_| self.tab == editor.active_tab());
        let e = &editor.tabs()[self.tab];
        let b = &e.buffer;
        let view = b.view_on(self.side);
        let index = self.top(b) + y;
        let (row, bytes, column, left) = if let Some(lines) = &self.wrapped {
            if index >= lines.len() {
                return Ok(());
            }
            let line = lines.line(index);
            (line.row, lines.bytes(b, index), line.column, line.column)
        } else {
            if index >= b.rows() {
                return Ok(());
            }
            (index, b.start(index)..b.end(index), 0, view.viewport.left)
        };
        let background = self.draw_gutter(out, e, row, bytes.start != b.start(row), colors)?;
        let underline_error = background.is_none() && self.marker == Some(((row + 1) as u32, true));
        let start = bytes.start;
        let spans = e
            .syntax
            .as_ref()
            .filter(|_| colors)
            .map_or(&[][..], |s| s.tokens());
        let base_color = if colors && e.syntax.is_none() {
            Color::White
        } else {
            Color::Reset
        };
        let mut token = spans.partition_point(|t| t.piece.end <= start);
        let selection = view.selection(&e.buffer).or_else(|| e.found.clone());
        let mut previous = (Color::Reset, false, false);
        let right = left + (self.width - self.gutter);
        let mut col = column;
        if let Some(bg) = background {
            queue!(out, SetBackgroundColor(bg))?;
        } else if underline_error {
            queue!(out, SetAttribute(Attribute::Underlined))?;
        }
        for (byte, g) in b.text()[bytes.clone()].grapheme_indices(true) {
            if col >= right {
                break;
            }
            let size = cell_width(g, col);
            let next = col + size;
            let visible = next.min(right).saturating_sub(col.max(left));
            if visible > 0 {
                let at = start + byte;
                while spans.get(token).is_some_and(|t| t.piece.end <= at) {
                    token += 1;
                }
                let color = spans.get(token).map_or(base_color, |t| t.color);
                let selected = selection.as_ref().is_some_and(|r| r.contains(&at));
                let matched = matching == Some(at) && !selected;
                if (color, selected, matched) != previous {
                    let (fg, bg) = if matched && colors && e.syntax.is_some() {
                        (Color::Black, Some(Color::Yellow))
                    } else {
                        (color, background)
                    };
                    queue!(out, SetAttribute(Attribute::Reset), SetForegroundColor(fg))?;
                    if let Some(bg) = bg {
                        queue!(out, SetBackgroundColor(bg))?;
                    } else if underline_error {
                        queue!(out, SetAttribute(Attribute::Underlined))?;
                    }
                    if selected {
                        queue!(out, SetAttribute(Attribute::Reverse))?;
                    } else if matched {
                        queue!(
                            out,
                            SetAttribute(Attribute::Bold),
                            SetAttribute(Attribute::Underlined)
                        )?;
                    }
                    previous = (color, selected, matched);
                }
                glyph(out, g, size, visible)?;
            }
            col = next;
        }
        if bytes.end == b.end(row)
            && col >= left
            && col < right
            && selection.is_some_and(|r| r.contains(&e.buffer.end(row)))
        {
            queue!(out, SetAttribute(Attribute::Reverse), Print(" "))?;
        }
        Ok(())
    }
}
