use crate::buffer::{cell_width, display_width};
use crate::editor::{Editor, Mode, Panel};
use crate::execution::{pane_height, Execution, State, Tab};
use crate::language::Completion;
use crate::shell;
use crossterm::cursor::{Hide, MoveTo, SetCursorStyle, Show};
use crossterm::event::{Event, KeyEventKind, MouseEvent, MouseEventKind};
use crossterm::queue;
use crossterm::style::{
    Attribute, Color, ContentStyle, Print, SetAttribute, SetBackgroundColor, SetForegroundColor,
    SetStyle,
};
use crossterm::terminal::{Clear, ClearType};
use std::io::{self, Write};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const HELP: &[&str] = &[
    "Flatcode keys",
    "",
    "Ctrl+O  Open file       Ctrl+S  Save         F6  Save as",
    "Ctrl+Q  Quit            F2  Standard / vi    F4  Format",
    "Ctrl+F  Find            F3 / Shift+F3  Next / previous match",
    "F5  Replace all (literal text)     Ctrl+K  Check syntax",
    "Ctrl+T  Open / hide terminal     Shift+PgUp/PgDn  Terminal history",
    "Mouse wheel / trackpad  Scroll the pane under the pointer",
    "F7  Run    F8  Debug / continue    F9  Toggle breakpoint    F12  Stop",
    "Debug: s step into, n over, o out, c continue, Tab output / variables",
    "Run pane: Up/Down source, PgUp/PgDn scroll, Left/Right pan, Esc stop/back",
    "Tab  Complete or indent     Up/Down or Tab  Choose     Enter  Accept",
    "",
    "Arrows, Home/End, Page Up/Down  Move     Ctrl+Home/End  File bounds",
    "Shift+movement  Select      Ctrl+A  Select all in an input mode",
    "Ctrl+C/X/V  Copy / cut / paste locally     Ctrl+Z/Y  Undo / redo",
    "",
    "Vi normal",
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
}

fn bottom_height(e: &Editor, body: usize) -> usize {
    if e.visible_shell().is_some() {
        shell::pane_height(body)
    } else if matches!(e.panel, Panel::Execution(_)) {
        pane_height(body)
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
    y: usize,
    height: usize,
    width: usize,
    colors: bool,
) -> io::Result<()> {
    if height == 0 {
        return Ok(());
    }
    clear_row(out, y)?;
    queue!(out, SetAttribute(Attribute::Reverse))?;
    let header = if screen.scrollback() == 0 {
        "Terminal".to_owned()
    } else {
        format!("Terminal  ({} rows back)", screen.scrollback())
    };
    let used = text(out, &header, 0, width)?;
    write!(out, "{:pad$}", "", pad = width - used)?;
    // Paint only the emulated cells. A child can clear or move within its own
    // screen without ever sending cursor, clipboard or title commands to ours.
    for row in 0..height - 1 {
        clear_row(out, y + 1 + row)?;
        let mut style = ContentStyle::new();
        for col in 0..width {
            let Some(cell) = screen.cell(row as u16, col as u16) else {
                break;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let next = shell_style(cell, colors);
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
    pub fn handle(&mut self, e: &mut Editor, event: Event, size: (u16, u16)) -> bool {
        if let Event::Mouse(mouse) = event {
            return self.wheel(e, mouse, size);
        }
        let input = matches!(event, Event::Key(k) if k.kind != KeyEventKind::Release)
            || matches!(event, Event::Paste(_));
        let shell_focused = e.visible_shell().is_some();
        e.handle(event, usize::from(size.1.saturating_sub(2).max(1)));
        if input && (!shell_focused || e.visible_shell().is_none()) {
            self.cursor_when_scrolled = None;
        }
        true
    }

    fn wheel(&mut self, e: &mut Editor, mouse: MouseEvent, size: (u16, u16)) -> bool {
        let delta = match mouse.kind {
            MouseEventKind::ScrollUp => -3,
            MouseEventKind::ScrollDown => 3,
            _ => return false,
        };
        let body = usize::from(size.1.saturating_sub(2));
        let y = usize::from(mouse.row);
        if mouse.column >= size.0
            || y >= body
            || !matches!(e.panel, Panel::Editing | Panel::Execution(_))
        {
            return false;
        }
        let pane = bottom_height(e, body);
        let source = body - pane;
        if y < source {
            let last = e.buffer.rows().saturating_sub(source);
            let top = self.top.saturating_add_signed(delta).min(last);
            if self.top == top {
                return false;
            }
            self.top = top;
            self.cursor_when_scrolled = Some(e.buffer.cursor());
        } else if y == source {
            return false; // pane header
        } else if let Some(shell) = e.shell.as_mut().filter(|s| s.visible) {
            shell.wheel(
                delta,
                mouse.column,
                (y - source - 1) as u16,
                mouse.modifiers,
            );
        } else if let Panel::Execution(run) = &mut e.panel {
            run.scroll_rows(delta, pane - 1);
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
        let shell = e.visible_shell().map(|s| s.screen());
        let pane = bottom_height(e, total_body);
        let body = total_body - pane;
        let position = run.and_then(Execution::entry_location);
        let b = &e.buffer;
        let digits = b.rows().to_string().len();
        let gutter = if width >= digits + 8 { digits + 2 } else { 0 };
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
        if let Some(screen) = shell {
            draw_shell(out, screen, body, pane, width, colors)?;
        } else if let Some(run) = run {
            draw_execution(out, run, body, pane, width)?;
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
        match (shell, &e.panel) {
            (Some(screen), _) => {
                text(
                    out,
                    "Ctrl+T Hide terminal   Wheel / Shift+PgUp/PgDn Scroll   exit Close shell",
                    0,
                    width,
                )?;
                if pane > 1 && screen.scrollback() == 0 && !screen.hide_cursor() {
                    let (y, x) = screen.cursor_position();
                    caret = Some((
                        usize::from(x).min(width - 1),
                        body + 1 + usize::from(y).min(pane - 2),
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
            let shape = if shell.is_some()
                || e.mode == Mode::ViNormal && matches!(e.panel, Panel::Editing)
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
