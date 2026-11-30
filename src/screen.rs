use crate::buffer::{cell_width, display_width};
use crate::editor::{Editor, Mode, Panel};
use crate::execution::{pane_height, Execution, State, Tab};
use crate::language::Completion;
use crossterm::cursor::{Hide, MoveTo, SetCursorStyle, Show};
use crossterm::queue;
use crossterm::style::{
    Attribute, Color, Print, SetAttribute, SetBackgroundColor, SetForegroundColor,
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
    "h j k l  Move    w b  Words    0 ^ $  Line    gg G  File",
    "i a I A  Insert    o O  Open line    Esc  Return to normal",
    "x dd  Delete    yy p  Copy / paste    u Ctrl+R  Undo / redo",
    "/  Find    n N  Repeat    :w  :wq  :q  :q!  :e path  :format  :check",
];

#[derive(Default)]
pub struct View {
    top: usize,
    left: usize,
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
        let pane = run.map_or(0, |_| pane_height(total_body));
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
        self.top = self.top.min(row).max((row + 1).saturating_sub(body.max(1)));
        self.left = self
            .left
            .min(col)
            .max((col + caret_width.min(available)).saturating_sub(available));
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
        if let Some(run) = run {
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
        match &e.panel {
            Panel::Execution(run) => {
                let hint = match run.state {
                    State::Paused(_) => {
                        "s Into  n Over  o Out  c Continue  b Break  Tab Output/Vars  x Stop"
                    }
                    State::Running | State::Stopping => {
                        "F12/x Stop   F9 Breakpoint   PgUp/PgDn Output"
                    }
                    _ => "Esc Edit   F7 Run   F8 Debug   F9 Breakpoint   PgUp/PgDn Output",
                };
                text(out, hint, 0, width)?;
                if body > 0 {
                    caret = Some((gutter + col - self.left, row - self.top));
                }
            }
            Panel::Help => {
                text(out, "Press any key to return", 0, width)?;
            }
            Panel::Confirm(_) => {
                text(
                    out,
                    "Unsaved changes. [S]ave  [D]iscard  [Esc] Cancel",
                    0,
                    width,
                )?;
            }
            Panel::Prompt(input) => {
                let value = format!("{}{}", input.label(), input.value);
                let x = display_width(input.label()) + display_width(&input.value[..input.cursor]);
                let left = (x + 1).saturating_sub(width);
                text(out, &value, left, width)?;
                caret = Some((x - left, height - 1));
            }
            Panel::Editing => {
                let cursor = (gutter + col - self.left, row - self.top);
                if let Some(c) = &e.completion {
                    let hint = format!(
                        "{}/{}  {}   Tab/Arrows choose   Enter accept   Esc cancel",
                        c.selected + 1,
                        c.choices.len(),
                        c.choices[c.selected]
                    );
                    text(out, &hint, 0, width)?;
                    completion_menu(out, c, cursor, width, body)?;
                } else {
                    let hint = if e.message.is_empty() {
                        "F1 Help  ^S Save  F4 Format  ^K Check  F7 Run  F8 Debug  F9 Break  ^Q Quit"
                    } else {
                        &e.message
                    };
                    text(out, hint, 0, width)?;
                }
                if body > 0 {
                    caret = Some(cursor);
                }
            }
        }
        queue!(out, SetAttribute(Attribute::Reset))?;
        if let Some((x, y)) = caret {
            let shape = if e.mode == Mode::ViNormal && matches!(e.panel, Panel::Editing) {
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
