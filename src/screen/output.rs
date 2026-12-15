use super::{highlighted_text, link_modifier, CellPosition, ClickTarget, ClickTracker, Update};
use crate::buffer::{display_width, grapheme_at_column};
use crate::editor::Editor;
use crate::execution::{DebugPane, Execution, Location, OutputHistory, State};
use crate::output_path;
use crate::runtime::diagnostic_location;
use crossterm::event::MouseEvent;
use std::io::{self, Write};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

// A hit covers a whole grapheme, including either cell of a wide character.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    line: usize,
    start: usize,
    end: usize,
}

enum SelectionLines {
    Output(Arc<OutputHistory>),
    Variables(Arc<[String]>),
}

impl SelectionLines {
    fn segment(&self, row: usize) -> Option<(usize, Range<usize>)> {
        match self {
            Self::Output(history) => history.segment(row),
            Self::Variables(lines) => lines.get(row).map(|line| (row, 0..line.len())),
        }
    }

    fn rows(&self) -> usize {
        match self {
            Self::Output(history) => history.rows,
            Self::Variables(lines) => lines.len(),
        }
    }

    fn line(&self, index: usize) -> &str {
        match self {
            Self::Output(history) => &history[index],
            Self::Variables(lines) => &lines[index],
        }
    }

    fn hit(&self, row: usize, column: usize) -> Option<Position> {
        let (line, span) = self.segment(row)?;
        let bytes = grapheme_at_column(&self.line(line)[span.clone()], column);
        Some(Position {
            line,
            start: span.start + bytes.start,
            end: span.start + bytes.end,
        })
    }
}

enum OutputLink {
    Error(Location),
    Image(PathBuf),
    Text(PathBuf),
}

impl OutputLink {
    fn at(
        line: &str,
        anchor: Position,
        entry: &str,
        mouse: MouseEvent,
        clicks: &mut ClickTracker,
    ) -> Option<Self> {
        if !link_modifier(mouse.modifiers) {
            if let Some(location) = diagnostic_location(line, entry) {
                return Some(Self::Error(location));
            }
        }
        if anchor.start == anchor.end {
            return None;
        }
        let path = output_path::path_at(line, anchor.start)?;
        if !link_modifier(mouse.modifiers)
            && !clicks.is_double_click(mouse, ClickTarget::Output(path.to_owned()))
        {
            return None;
        }
        Some(if output_path::is_image(path) {
            Self::Image(path.to_owned())
        } else {
            Self::Text(path.to_owned())
        })
    }
}

pub(super) struct DebugSelection {
    lines: SelectionLines,
    body: Range<usize>,
    columns: Range<usize>,
    left: usize,
    first: usize,
    down: CellPosition,
    anchor: Position,
    head: Option<Position>,
    link: Option<OutputLink>,
}

impl DebugSelection {
    pub fn begin(
        run: &Execution,
        pane: DebugPane,
        body: Range<usize>,
        columns: Range<usize>,
        mouse: MouseEvent,
        clicks: &mut ClickTracker,
    ) -> Option<Self> {
        let at = (mouse.row, mouse.column);
        let (row, col) = (usize::from(at.0), usize::from(at.1));
        if !body.contains(&row) || !columns.contains(&col) {
            return None;
        }
        let (lines, left) = match pane {
            DebugPane::Output => (SelectionLines::Output(Arc::clone(&run.output)), 0),
            DebugPane::Variables => {
                let State::Paused(pause) = &run.state else {
                    return None;
                };
                (
                    SelectionLines::Variables(Arc::clone(&pause.inspector)),
                    run.variables_left,
                )
            }
        };
        let first = run.first_row(pane, body.len());
        let anchor = lines.hit(first + row - body.start, left + col - columns.start)?;
        // Resolve against the original logical line, even on wrapped rows.
        let link = if pane == DebugPane::Output {
            OutputLink::at(lines.line(anchor.line), anchor, &run.entry, mouse, clicks)
        } else {
            None
        };
        Some(Self {
            lines,
            body,
            columns,
            left,
            first,
            down: at,
            anchor,
            head: None,
            link,
        })
    }

    pub fn pane(&self) -> DebugPane {
        match self.lines {
            SelectionLines::Output(_) => DebugPane::Output,
            SelectionLines::Variables(_) => DebugPane::Variables,
        }
    }

    pub fn fits(&self, body: Range<usize>, columns: Range<usize>) -> bool {
        self.body == body && self.columns == columns
    }

    pub fn started_on_row(&self, row: u16) -> bool {
        self.down.0 == row
    }

    fn position(&self, (row, col): CellPosition) -> Position {
        let row = usize::from(row).clamp(self.body.start, self.body.end - 1);
        let col = usize::from(col).clamp(self.columns.start, self.columns.end - 1);
        let index = self.first + row - self.body.start;
        self.lines
            .hit(index, self.left + col - self.columns.start)
            .unwrap_or_else(|| {
                // A drag into unused rows selects through the last logical line.
                let last = self.lines.rows() - 1;
                self.lines
                    .hit(last, usize::MAX)
                    .expect("selection has an anchor")
            })
    }

    pub fn extend(&mut self, at: CellPosition) {
        self.head = Some(self.position(at));
    }

    pub fn pan(&mut self, run: &mut Execution, at: CellPosition, direction: isize) -> bool {
        let SelectionLines::Variables(lines) = &self.lines else {
            return false;
        };
        const STEP: usize = 4;
        let left = if direction < 0 {
            self.left.saturating_sub(STEP)
        } else {
            let row = self.first + usize::from(at.0) - self.body.start;
            let Some(line) = lines.get(row) else {
                return false;
            };
            // On a later line the exclusive endpoint can sit after the last glyph.
            let width = display_width(line) + usize::from(row > self.anchor.line);
            let limit = width.saturating_sub(self.columns.len());
            if self.left >= limit {
                return false;
            }
            (self.left + STEP).min(limit)
        };
        if self.left == left {
            return false;
        }
        self.left = left;
        run.variables_left = left;
        self.extend(at);
        true
    }

    pub fn scroll(&mut self, run: &mut Execution, at: CellPosition, delta: isize) -> bool {
        if !self.body.contains(&usize::from(at.0)) || !self.columns.contains(&usize::from(at.1)) {
            return false;
        }
        let last = self.lines.rows().saturating_sub(self.body.len());
        let first = self.first.saturating_add_signed(delta).min(last);
        if self.first == first {
            return false;
        }
        self.first = first;
        run.scroll_rows(self.pane(), delta, self.body.len());
        self.extend(at);
        true
    }

    fn selected_bytes(&self, row: usize) -> Range<usize> {
        let Some(head) = self.head else { return 0..0 };
        let (first, last) = (self.anchor.min(head), self.anchor.max(head));
        if !(first.line..=last.line).contains(&row) {
            return 0..0;
        }
        let line = self.lines.line(row);
        let start = if row == first.line { first.start } else { 0 };
        let end = if row != last.line {
            line.len() + 1
        } else if self.pane() == DebugPane::Variables && first.line != last.line {
            // In a multiline selection the last position is a text boundary.
            last.start
        } else {
            last.end
        };
        start..end
    }

    pub fn draw_row(&self, out: &mut impl Write, offset: usize) -> io::Result<()> {
        let row = self.first + offset;
        if let Some((index, span)) = self.lines.segment(row) {
            let line = self.lines.line(index);
            let selected = self.selected_bytes(index);
            // Only a real newline gets a selectable cell after the text.
            let end = span.end + usize::from(span.end == line.len());
            let highlight = selected.start.saturating_sub(span.start)
                ..selected.end.min(end).saturating_sub(span.start);
            highlighted_text(out, &line[span], self.left, self.columns.len(), highlight)?;
        }
        Ok(())
    }

    pub fn copy(&self) -> Option<Update> {
        let head = self.head?;
        let mut text = String::new();
        let mut image = None;
        for row in self.anchor.line.min(head.line)..=self.anchor.line.max(head.line) {
            let line = self.lines.line(row);
            let bytes = self.selected_bytes(row);
            let selected = &line[bytes.start..bytes.end.min(line.len())];
            if self.pane() == DebugPane::Output && self.anchor.line == head.line {
                image = output_path::selected_image(selected).map(ToOwned::to_owned);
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
            pane: match self.pane() {
                DebugPane::Output => "Output",
                DebugPane::Variables => "Variables",
            },
            image,
        })
    }

    pub fn hint(&self) -> &'static str {
        match (&self.link, self.head) {
            (Some(OutputLink::Image(_)), None) => {
                "Release on image to open   Drag to copy   Esc Cancel"
            }
            (Some(OutputLink::Text(_)), None) => {
                "Release to open in Flatcode   Drag to copy   Esc Cancel"
            }
            (Some(OutputLink::Error(_)), None) => {
                "Release to go to error   Drag to copy   Esc Cancel"
            }
            _ => "Release to copy   Esc Cancel",
        }
    }

    pub fn release(&mut self, at: CellPosition, editor: &mut Editor) -> Update {
        if self.head.is_some() || at != self.down {
            self.extend(at);
            return self.copy().unwrap_or(Update::Redraw);
        }
        if let Some(link) = self.link.take() {
            match link {
                OutputLink::Image(path) => return Update::OpenImage(path),
                OutputLink::Text(path) => editor.open_output_file(path),
                OutputLink::Error(at) => editor.follow_output_error(at),
            }
        }
        Update::Redraw
    }
}
