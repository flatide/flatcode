use crate::buffer::{cell_width, display_width, Buffer};
use crate::editor::{Editor, Panel};
use crate::execution::{pane_height, Execution, State, Tab};
use crate::language::Completion;
use crossterm::cursor::{Hide, MoveTo, SetCursorStyle, Show};
use crossterm::event::{
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::queue;
use crossterm::style::{
    Attribute, Color, ContentStyle, Print, SetAttribute, SetBackgroundColor, SetForegroundColor,
    SetStyle,
};
use crossterm::terminal::{Clear, ClearType};
use std::io::{self, Write};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const HELP: &[&str] = &[
    "Flatcode keys",
    "Ctrl+O  Open file       Ctrl+S  Save         F6  Save as",
    "Ctrl+Q  Quit            F2  Standard / vi    F4  Format",
    "Ctrl+F  Find            F3 / Shift+F3  Next / previous match",
    "F5  Replace all (literal text)     Ctrl+K  Check syntax",
    "Ctrl+/ or Ctrl+7  Toggle line comments    Vi commands  :comment / :uncomment",
    "Ctrl+T Open/hide terminal   Ctrl+G Switch focus   Shift+PgUp/PgDn History",
    "Wheel / trackpad  Scroll pane under pointer    Left-drag in terminal  Copy text",
    "Drag terminal title or Alt+Up/Down  Resize terminal",
    "F7  Run    F8  Debug / continue    F9  Toggle breakpoint    F12  Stop",
    "Debug: s step into, n over, o out, c continue, Tab output / variables",
    "Run pane: Up/Down source, PgUp/PgDn scroll, Left/Right pan, Esc stop/back",
    "Tab  Complete or indent     Up/Down or Tab  Choose     Enter  Accept",
    "Arrows, Home/End, Page Up/Down  Move     Ctrl+Home/End  File bounds",
    "Click  Move caret    Drag / Shift+movement  Select    Shift+click  Extend",
    "Ctrl+A  All (input mode)   Ctrl+C/X/V  Copy/cut/paste locally   Ctrl+Z/Y  Undo/redo",
    "Vi: v  Visual selection   Move to extend   y d c  Copy/delete/change   Esc  Cancel",
    "dw cw yw  Delete/change/copy word   ciw  Change inner word   f<char>  Find on line",
    "h j k l  Move   w b  Words   0 ^ $  Line   gg G  File   12G/12<Enter>  Line 12",
    "i a I A  Insert    o O  Open line    Esc  Return to normal",
    "x dd  Delete   12dd  Delete 12 lines   yy p  Copy/paste   u Ctrl+R  Undo/redo",
    "/  Find    n N  Repeat    :w  :wq  :q  :q!  :e path  :format  :check  :terminal",
];

#[derive(Default)]
pub struct View {
    top: usize,
    left: usize,
    // A wheel gesture can leave the editing cursor outside the viewport.
    cursor_when_scrolled: Option<usize>,
    drag: Option<MouseDrag>,
}

pub enum Update {
    None,
    Redraw,
    Copy(String),
}

// (row, column) sorts in reading order, including for a backwards drag.
type CellPosition = (u16, u16);

enum MouseDrag {
    Source {
        anchor: usize,
        last_cell: CellPosition,
    },
    Terminal(Box<TerminalSelection>),
    Divider {
        start_row: usize,
        previous_height: Option<usize>,
        moved: bool,
    },
}

struct TerminalSelection {
    // The shell keeps reading its PTY while the user selects this frame.
    screen: vt100::Screen,
    anchor: CellPosition,
    head: Option<CellPosition>,
}

impl TerminalSelection {
    fn range(&self, head: CellPosition) -> Range<CellPosition> {
        let (start_row, mut start_col) = self.anchor.min(head);
        let (end_row, end_col) = self.anchor.max(head);
        if self
            .screen
            .cell(start_row, start_col)
            .is_some_and(|c| c.is_wide_continuation())
        {
            start_col = start_col.saturating_sub(1);
        }
        let width = if self
            .screen
            .cell(end_row, end_col)
            .is_some_and(|c| c.is_wide())
        {
            2
        } else {
            1
        };
        let after_end = end_col
            .saturating_add(width)
            .min(self.screen.size().1.get());
        (start_row, start_col)..(end_row, after_end)
    }

    fn text(&self, end: CellPosition) -> Option<String> {
        if self.head.is_none() && end == self.anchor {
            return None;
        }
        let range = self.range(end);
        let (start_row, start_col) = range.start;
        let (end_row, end_col) = range.end;
        let text = self
            .screen
            .contents_between(start_row, start_col, end_row, end_col);
        (!text.is_empty()).then_some(text)
    }
}

struct PaneLayout {
    // The source fills the rows above the execution and terminal panes.
    execution: Range<usize>,
    terminal: Range<usize>,
}

impl PaneLayout {
    fn new(e: &Editor, height: u16) -> Self {
        let body = usize::from(height.saturating_sub(2));
        let terminal_rows = e.visible_shell().map_or(0, |_| e.shell_height(height));
        let editor_rows = body - terminal_rows;
        let execution_rows = if matches!(e.panel, Panel::Execution(_)) && !e.shell_focused() {
            pane_height(editor_rows)
        } else {
            0
        };
        Self {
            execution: editor_rows - execution_rows..editor_rows,
            terminal: editor_rows..body,
        }
    }
}

fn gutter_width(rows: usize, width: usize) -> usize {
    let digits = rows.to_string().len();
    if width >= digits + 8 {
        digits + 2
    } else {
        0
    }
}

// All externally supplied text (including paths and status messages) goes
// through the same cell clipping and control-character rendering as the buffer.
fn glyph(out: &mut impl Write, g: &str, size: usize, visible: usize) -> io::Result<()> {
    if visible < size || g == "\t" {
        write!(out, "{:visible$}", "")
    } else if g.chars().any(char::is_control) {
        write!(out, "�")
    } else if g.width() == 0 {
        write!(out, "◌{g}")
    } else {
        write!(out, "{g}")
    }
}

fn text(out: &mut impl Write, s: &str, left: usize, width: usize) -> io::Result<usize> {
    let mut col = 0;
    let right = left + width;
    for g in s.graphemes(true) {
        if col >= right {
            break;
        }
        let size = cell_width(g, col);
        let next = col + size;
        let visible = next.min(right).saturating_sub(col.max(left));
        if visible > 0 {
            glyph(out, g, size, visible)?
        }
        col = next;
    }
    Ok(col.saturating_sub(left).min(width))
}

fn clear_row(out: &mut impl Write, row: usize) -> io::Result<()> {
    queue!(
        out,
        MoveTo(0, row as u16),
        SetAttribute(Attribute::Reset),
        Clear(ClearType::CurrentLine)
    )
}

fn completion_menu(
    out: &mut impl Write,
    c: &Completion,
    cursor: (usize, usize),
    width: usize,
    body: usize,
) -> io::Result<()> {
    let (col, row) = cursor;
    let needed = c.choices.len().min(6);
    let below = body.saturating_sub(row + 1);
    let opens_below = below >= needed || below >= row;
    let count = needed.min(if opens_below { below } else { row });
    if count == 0 {
        return Ok(());
    }
    let y = if opens_below { row + 1 } else { row - count };
    let first = (c.selected + 1).saturating_sub(count);
    let choices = &c.choices[first..first + count];
    let menu_width = choices
        .iter()
        .map(|s| display_width(s) + 3)
        .max()
        .unwrap_or(1)
        .min(width);
    let x = col.min(width - menu_width);
    for (i, s) in choices.iter().enumerate() {
        let marker = if first + i == c.selected { "> " } else { "  " };
        queue!(
            out,
            MoveTo(x as u16, (y + i) as u16),
            SetAttribute(Attribute::Reverse)
        )?;
        let used = text(out, &format!("{marker}{s}"), 0, menu_width)?;
        write!(out, "{:pad$}", "", pad = menu_width - used)?;
        queue!(out, SetAttribute(Attribute::Reset))?;
    }
    Ok(())
}

fn shell_style(cell: &vt100::Cell, colors: bool) -> ContentStyle {
    let mut style = ContentStyle::new();
    if colors {
        let color = |c| match c {
            vt100::Color::Default => None,
            vt100::Color::Idx(i) => Some(Color::AnsiValue(i)),
            vt100::Color::Rgb(r, g, b) => Some(Color::Rgb { r, g, b }),
        };
        style.foreground_color = color(cell.fgcolor());
        style.background_color = color(cell.bgcolor());
    }
    for (enabled, attr) in [
        (cell.bold(), Attribute::Bold),
        (cell.dim(), Attribute::Dim),
        (cell.italic(), Attribute::Italic),
        (cell.underline(), Attribute::Underlined),
        (cell.inverse(), Attribute::Reverse),
    ] {
        if enabled {
            style.attributes.set(attr);
        }
    }
    style
}

fn draw_shell(
    out: &mut impl Write,
    screen: &vt100::Screen,
    selected: Option<Range<CellPosition>>,
    rows: &Range<usize>,
    width: usize,
    colors: bool,
    focused: bool,
) -> io::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    clear_row(out, rows.start)?;
    queue!(out, SetAttribute(Attribute::Reverse))?;
    let mut header = if screen.scrollback() == 0 {
        "Terminal".to_owned()
    } else {
        format!("Terminal  ({} rows back)", screen.scrollback())
    };
    header.push_str(if focused {
        "  |  Shell focused   Ctrl+G to editor"
    } else {
        "  |  Editor focused   Ctrl+G to shell"
    });
    header.push_str("   Drag title or Alt+Up/Down to resize");
    let used = text(out, &header, 0, width)?;
    write!(out, "{:pad$}", "", pad = width - used)?;
    // Paint only the emulated cells. A child can clear or move within its own
    // screen without ever sending cursor, clipboard or title commands to ours.
    for (row, y) in (rows.start + 1..rows.end).enumerate() {
        clear_row(out, y)?;
        let mut style = ContentStyle::new();
        for col in 0..width {
            let Some(cell) = screen.cell(row as u16, col as u16) else {
                break;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut next = shell_style(cell, colors);
            if selected
                .as_ref()
                .is_some_and(|r| r.contains(&(row as u16, col as u16)))
            {
                next.attributes.toggle(Attribute::Reverse);
            }
            if next != style {
                queue!(out, SetAttribute(Attribute::Reset), SetStyle(next))?;
                style = next;
            }
            if cell.has_contents() {
                let cells = if cell.is_wide() { 2 } else { 1 };
                glyph(out, cell.contents(), cells, cells.min(width - col))?;
            } else {
                out.write_all(b" ")?;
            }
        }
    }
    Ok(())
}

fn draw_execution(
    out: &mut impl Write,
    run: &Execution,
    y: usize,
    height: usize,
    width: usize,
) -> io::Result<()> {
    if height == 0 {
        return Ok(());
    }
    clear_row(out, y)?;
    queue!(out, SetAttribute(Attribute::Reverse))?;
    let name = if run.tab == Tab::Output {
        "Output"
    } else {
        "Variables"
    };
    let mut header = format!("{} {} | {name}", run.kind.name(), run.state.label());
    if let State::Paused(p) = &run.state {
        header.push_str(&format!(
            " | {} line {}:{} ({})",
            p.thread,
            p.at.line,
            p.at.column + 1,
            p.reason
        ));
        if p.at.source != run.entry {
            header.push_str(&format!(" | {}", p.at.source));
        }
    }
    let used = text(out, &header, 0, width)?;
    write!(out, "{:pad$}", "", pad = width - used)?;
    let count = height - 1;
    let first = run.first_row(count);
    for i in 0..count {
        clear_row(out, y + 1 + i)?;
        if let Some(line) = run.row(first + i) {
            text(out, line, run.left, width)?;
        }
    }
    Ok(())
}

impl View {
    pub fn handle(&mut self, e: &mut Editor, event: Event, size: (u16, u16)) -> Update {
        let panes = PaneLayout::new(e, size.1);
        if let Event::Mouse(mouse) = event {
            let delta = match mouse.kind {
                MouseEventKind::ScrollUp => -3,
                MouseEventKind::ScrollDown => 3,
                _ => return self.mouse_button(e, mouse, size.0, &panes),
            };
            let selecting_source = matches!(self.drag, Some(MouseDrag::Source { .. }));
            if selecting_source && usize::from(mouse.row) >= panes.execution.start {
                return Update::None;
            }
            let canceled = !selecting_source && self.drag.take().is_some();
            return if self.wheel(e, mouse, size.0, &panes, delta) || canceled {
                Update::Redraw
            } else {
                Update::None
            };
        }
        let input = matches!(event, Event::Key(k) if k.kind != KeyEventKind::Release)
            || matches!(event, Event::Paste(_));
        let shell_focused = e.shell_focused();
        if input || matches!(event, Event::Resize(..) | Event::FocusLost) {
            if let Some(drag) = self.drag.take() {
                if matches!(event, Event::Key(k) if k.code == KeyCode::Esc) {
                    match drag {
                        MouseDrag::Source { anchor, .. } => e.select_source(anchor, anchor),
                        MouseDrag::Divider {
                            previous_height, ..
                        } => {
                            e.set_shell_preference(previous_height);
                        }
                        MouseDrag::Terminal(_) => {}
                    }
                    return Update::Redraw;
                }
            }
        }
        if input && shell_focused {
            e.message.clear();
        }
        e.handle(event, panes.terminal.start.max(1));
        if input && (!shell_focused || !e.shell_focused()) {
            self.cursor_when_scrolled = None;
        }
        Update::Redraw
    }

    fn source_offset(&self, buffer: &Buffer, cell: CellPosition, width: u16, rows: usize) -> usize {
        let row = self.top + usize::from(cell.0).min(rows - 1);
        if row >= buffer.rows() {
            return buffer.text().len();
        }
        let gutter = gutter_width(buffer.rows(), usize::from(width));
        let column = usize::from(cell.1.min(width - 1));
        if column < gutter {
            return buffer.start(row);
        }
        buffer.offset_at_column(row, self.left + column - gutter)
    }

    fn mouse_button(
        &mut self,
        e: &mut Editor,
        mouse: MouseEvent,
        width: u16,
        panes: &PaneLayout,
    ) -> Update {
        if width == 0 || !matches!(e.panel, Panel::Editing | Panel::Execution(_)) {
            return Update::None;
        }
        let terminal = &panes.terminal;
        let row = usize::from(mouse.row);
        let pointer = (mouse.row, mouse.column);
        let terminal_cell = (
            row.saturating_sub(terminal.start + 1)
                .min(terminal.len().saturating_sub(2)) as u16,
            mouse.column.min(width - 1),
        );
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.drag = None;
                if row >= terminal.end || mouse.column >= width {
                    return Update::None;
                }
                if row < panes.execution.start {
                    let at = self.source_offset(&e.buffer, pointer, width, panes.execution.start);
                    let anchor = if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                        e.buffer.selection_anchor()
                    } else {
                        at
                    };
                    self.cursor_when_scrolled = None;
                    e.select_source(anchor, at);
                    self.drag = Some(MouseDrag::Source {
                        anchor,
                        last_cell: pointer,
                    });
                    return Update::Redraw;
                }
                if !terminal.contains(&row) {
                    return Update::None;
                }
                if row == terminal.start {
                    self.drag = Some(MouseDrag::Divider {
                        start_row: row,
                        previous_height: e.preferred_shell_rows(),
                        moved: false,
                    });
                    return Update::Redraw;
                }
                let Some(shell) = e.visible_shell() else {
                    return Update::None;
                };
                self.drag = Some(MouseDrag::Terminal(Box::new(TerminalSelection {
                    screen: shell.screen().clone(),
                    anchor: terminal_cell,
                    head: None,
                })));
                if e.shell_focused() {
                    e.message.clear();
                }
            }
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
                let Some(mut drag) = self.drag.take() else {
                    return Update::None;
                };
                let released = matches!(mouse.kind, MouseEventKind::Up(_));
                match &mut drag {
                    MouseDrag::Source { anchor, last_cell } => {
                        if pointer != *last_cell && panes.execution.start > 0 {
                            let at = self.source_offset(
                                &e.buffer,
                                pointer,
                                width,
                                panes.execution.start,
                            );
                            e.select_source(*anchor, at);
                            *last_cell = pointer;
                        }
                    }
                    MouseDrag::Divider {
                        start_row,
                        previous_height,
                        moved,
                    } => {
                        if released && row == *start_row {
                            e.set_shell_preference(*previous_height);
                            if !*moved && mouse.column < width {
                                e.focus_shell(true);
                            }
                        } else {
                            *moved |= row != *start_row;
                            e.set_shell_height(terminal.end.saturating_sub(row));
                        }
                    }
                    MouseDrag::Terminal(selection) => {
                        if !released {
                            selection.head = Some(terminal_cell);
                        } else if selection.head.is_none()
                            && terminal_cell == selection.anchor
                            && terminal.contains(&row)
                            && row > terminal.start
                            && mouse.column < width
                        {
                            e.focus_shell(true);
                        } else if let Some(text) = selection.text(terminal_cell) {
                            return Update::Copy(text);
                        }
                    }
                }
                if !released {
                    self.drag = Some(drag);
                }
            }
            _ => return Update::None,
        }
        Update::Redraw
    }

    fn wheel(
        &mut self,
        e: &mut Editor,
        mouse: MouseEvent,
        width: u16,
        panes: &PaneLayout,
        delta: isize,
    ) -> bool {
        let y = usize::from(mouse.row);
        if mouse.column >= width
            || y >= panes.terminal.end
            || !matches!(e.panel, Panel::Editing | Panel::Execution(_))
        {
            return false;
        }
        let source = panes.execution.start;
        if y < source {
            let last = e.buffer.rows().saturating_sub(source);
            let top = self.top.saturating_add_signed(delta).min(last);
            if self.top == top {
                return false;
            }
            self.top = top;
            if let Some(MouseDrag::Source { anchor, .. }) = self.drag {
                let pointer = (mouse.row, mouse.column);
                let at = self.source_offset(&e.buffer, pointer, width, source);
                e.select_source(anchor, at);
                self.drag = Some(MouseDrag::Source {
                    anchor,
                    last_cell: pointer,
                });
            }
            self.cursor_when_scrolled = Some(e.buffer.cursor());
        } else if y == source || y == panes.terminal.start {
            return false; // pane header
        } else if panes.terminal.contains(&y) {
            if e.shell_focused() {
                e.message.clear();
            }
            let Some(shell) = &mut e.shell else {
                return false;
            };
            shell.wheel(
                delta,
                mouse.column,
                (y - panes.terminal.start - 1) as u16,
                mouse.modifiers,
            );
        } else if let Panel::Execution(run) = &mut e.panel {
            run.scroll_rows(delta, panes.execution.len() - 1);
        }
        true
    }

    pub fn draw(
        &mut self,
        out: &mut impl Write,
        e: &Editor,
        size: (u16, u16),
        colors: bool,
    ) -> io::Result<()> {
        let (width, height) = (usize::from(size.0), usize::from(size.1));
        if width == 0 || height == 0 {
            return Ok(());
        }
        let total_body = height.saturating_sub(2);
        let run = match &e.panel {
            Panel::Execution(run) => Some(&**run),
            _ => None,
        };
        let live_shell = e.visible_shell().map(|s| s.screen());
        let stale_drag = match &self.drag {
            Some(MouseDrag::Terminal(selection)) => {
                live_shell.is_none_or(|screen| selection.screen.size() != screen.size())
            }
            Some(MouseDrag::Divider { .. }) => live_shell.is_none(),
            _ => false,
        };
        if stale_drag {
            self.drag = None;
        }
        let selection = match &self.drag {
            Some(MouseDrag::Terminal(s)) => Some(s.as_ref()),
            _ => None,
        };
        let shell = selection.map(|s| &s.screen).or(live_shell);
        let panes = PaneLayout::new(e, size.1);
        let body = panes.execution.start;
        let shell_focused = e.shell_focused();
        let position = run.and_then(Execution::entry_location);
        let b = &e.buffer;
        let gutter = gutter_width(b.rows(), width);
        let available = width - gutter;
        let row = b.row();
        let col = b.column();
        let caret_width = b
            .line(row)
            .get(b.cursor() - b.start(row)..)
            .and_then(|tail| tail.graphemes(true).next())
            .map_or(1, |g| cell_width(g, col));
        if self.cursor_when_scrolled == Some(b.cursor()) {
            self.top = self.top.min(b.rows().saturating_sub(body));
        } else {
            self.cursor_when_scrolled = None;
            self.top = self.top.min(row).max((row + 1).saturating_sub(body.max(1)));
        }
        self.left = self
            .left
            .min(col)
            .max((col + caret_width.min(available)).saturating_sub(available));
        let source_cursor = row
            .checked_sub(self.top)
            .filter(|y| *y < body)
            .map(|y| (gutter + col - self.left, y));
        queue!(out, Hide)?;
        for y in 0..body {
            clear_row(out, y)?;
            if matches!(e.panel, Panel::Help) {
                if let Some(line) = HELP.get(y) {
                    text(out, line, 0, width)?;
                }
                continue;
            }
            let line_row = self.top + y;
            if line_row >= b.rows() {
                continue;
            }
            let marked = position.is_some_and(|p| p.line as usize == line_row + 1);
            let failed = marked && run.is_some_and(|r| matches!(r.state, State::Failed(_)));
            if gutter > 0 {
                let digits = gutter - 2;
                if colors {
                    queue!(
                        out,
                        SetForegroundColor(if line_row == row {
                            Color::Cyan
                        } else {
                            Color::DarkGrey
                        })
                    )?;
                }
                let bp = if b.breakpoints.contains(&((line_row + 1) as u32)) {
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
                queue!(
                    out,
                    Print(format!("{:>digits$}{bp}{pointer}", line_row + 1)),
                    SetAttribute(Attribute::Reset)
                )?;
            }
            let background = (colors && marked).then_some(if failed {
                Color::DarkRed
            } else {
                Color::DarkBlue
            });
            self.code_line(out, e, line_row, available, colors, background)?;
        }
        if let Some(run) = run {
            draw_execution(
                out,
                run,
                panes.execution.start,
                panes.execution.len(),
                width,
            )?;
        }
        if let Some(screen) = shell {
            let selected = selection.and_then(|s| s.head.map(|head| s.range(head)));
            draw_shell(
                out,
                screen,
                selected,
                &panes.terminal,
                width,
                colors,
                shell_focused,
            )?;
        }
        if height >= 2 {
            clear_row(out, total_body)?;
            queue!(out, SetAttribute(Attribute::Reverse))?;
            let name = e
                .file
                .path
                .as_ref()
                .map_or_else(|| "[untitled]".into(), |p| p.to_string_lossy());
            let dirty = if e.file.dirty(b.text()) { " [+]" } else { "" };
            let status = format!(
                " {}{dirty}  {name}",
                run.map_or(e.mode.label(), |r| r.kind.name())
            );
            let position = format!("  Ln {}  Col {} ", row + 1, col + 1);
            let room = if width >= 32 {
                width.saturating_sub(position.len())
            } else {
                width
            };
            let used = text(out, &status, 0, room)?;
            write!(out, "{:pad$}", "", pad = room - used)?;
            if room < width {
                text(out, &position, 0, width - room)?;
            }
        }
        clear_row(out, height - 1)?;
        let mut caret = None;
        match (
            shell.filter(|_| shell_focused || selection.is_some()),
            &e.panel,
        ) {
            (Some(screen), _) => {
                text(
                    out,
                    if selection.is_some() {
                        "Release to copy   Esc Cancel"
                    } else if !e.message.is_empty() {
                        &e.message
                    } else {
                        "Ctrl+T Hide terminal   Drag to copy   Wheel / Shift+PgUp/PgDn Scroll   exit Close shell"
                    },
                    0,
                    width,
                )?;
                if selection.is_none()
                    && panes.terminal.len() > 1
                    && screen.scrollback() == 0
                    && !screen.hide_cursor()
                {
                    let (y, x) = screen.cursor_position();
                    caret = Some((
                        usize::from(x).min(width - 1),
                        panes.terminal.start + 1 + usize::from(y).min(panes.terminal.len() - 2),
                    ));
                }
            }
            (None, Panel::Execution(run)) => {
                let hint = match run.state {
                    State::Paused(_) => {
                        "s Into  n Over  o Out  c Continue  b Break  Tab Output/Vars  x Stop"
                    }
                    State::Running | State::Stopping => {
                        "F12/x Stop   F9 Breakpoint   Wheel/PgUp/PgDn Scroll"
                    }
                    _ => "Esc Edit   F7 Run   F8 Debug   F9 Breakpoint   Wheel/PgUp/PgDn Scroll",
                };
                text(
                    out,
                    if e.message.is_empty() {
                        hint
                    } else {
                        &e.message
                    },
                    0,
                    width,
                )?;
                caret = source_cursor;
            }
            (None, Panel::Help) => {
                text(out, "Press any key to return", 0, width)?;
            }
            (None, Panel::Confirm(_)) => {
                text(
                    out,
                    "Unsaved changes. [S]ave  [D]iscard  [Esc] Cancel",
                    0,
                    width,
                )?;
            }
            (None, Panel::Prompt(input)) => {
                let value = format!("{}{}", input.label(), input.value);
                let x = display_width(input.label()) + display_width(&input.value[..input.cursor]);
                let left = (x + 1).saturating_sub(width);
                text(out, &value, left, width)?;
                caret = Some((x - left, height - 1));
            }
            (None, Panel::Editing) => {
                if let Some(c) = &e.completion {
                    let hint = format!(
                        "{}/{}  {}   Tab/Arrows choose   Enter accept   Esc cancel",
                        c.selected + 1,
                        c.choices.len(),
                        c.choices[c.selected]
                    );
                    text(out, &hint, 0, width)?;
                    if let Some(cursor) = source_cursor {
                        completion_menu(out, c, cursor, width, body)?;
                    }
                } else {
                    let hint = if e.message.is_empty() {
                        "F1 Help ^T Terminal ^S Save F4 Format ^K Check F7 Run F8 Debug F9 Break ^Q Quit"
                    } else {
                        &e.message
                    };
                    text(out, hint, 0, width)?;
                }
                caret = source_cursor;
            }
        }
        queue!(out, SetAttribute(Attribute::Reset))?;
        if let Some((x, y)) = caret {
            let shape = if shell_focused || e.mode.vi_command() && matches!(e.panel, Panel::Editing)
            {
                SetCursorStyle::SteadyBlock
            } else {
                SetCursorStyle::SteadyBar
            };
            queue!(out, MoveTo(x as u16, y as u16), shape, Show)?;
        }
        out.flush()
    }

    fn code_line(
        &self,
        out: &mut impl Write,
        e: &Editor,
        row: usize,
        width: usize,
        colors: bool,
        background: Option<Color>,
    ) -> io::Result<()> {
        let start = e.buffer.start(row);
        let spans = &e.syntax.tokens;
        let mut token = spans.partition_point(|t| t.piece.end <= start);
        let selection = e.buffer.selection().or_else(|| e.found.clone());
        let mut previous = (Color::Reset, false);
        let right = self.left + width;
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
            let visible = next.min(right).saturating_sub(col.max(self.left));
            if visible > 0 {
                let at = start + byte;
                while spans.get(token).is_some_and(|t| t.piece.end <= at) {
                    token += 1;
                }
                let color = if colors {
                    spans.get(token).map_or(Color::Reset, |t| t.color)
                } else {
                    Color::Reset
                };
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
        if col >= self.left
            && col < right
            && selection.is_some_and(|r| r.contains(&e.buffer.end(row)))
        {
            queue!(out, SetAttribute(Attribute::Reverse), Print(" "))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU16;

    #[test]
    fn terminal_selection_snaps_to_wide_glyphs_and_joins_only_soft_wraps() {
        let size = NonZeroU16::new(5).unwrap();
        let mut parser = vt100::Parser::new(size, size, 0);
        parser.process("A한e\u{301}Bcd\r\n\r\n\x1b[31m끝!\x1b[m".as_bytes());
        // The first line wraps after B. The next logical line is empty.
        let mut selection = TerminalSelection {
            screen: parser.screen().clone(),
            anchor: (0, 2), // second cell of 한
            head: None,
        };
        assert_eq!(selection.text((0, 2)), None);
        assert_eq!(
            selection.text((3, 0)).as_deref(),
            Some("한e\u{301}Bcd\n\n끝")
        );
        selection.anchor = (3, 1); // drag backwards from the second cell of 끝
        assert_eq!(
            selection.text((0, 1)).as_deref(),
            Some("한e\u{301}Bcd\n\n끝")
        );
        selection.head = Some((3, 1));
        assert_eq!(selection.text((3, 1)).as_deref(), Some("끝"));
    }
}
