use crate::buffer::{cell_width, display_width, Side};
use crate::editor::{
    ArgumentField, ArgumentRow, BottomTab, BrowserPurpose, Editor, FileBrowser, Input, Mode, Panel,
    PromptKind, Repaint,
};
use crate::execution::{DebugPane, Execution, Kind, State};
use crate::language::{matching_bracket, Completion, Language, Signature};
use alacritty_terminal::grid::{Dimensions, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags, LineLength};
use alacritty_terminal::Grid;
use crossterm::cursor::{Hide, MoveTo, RestorePosition, SavePosition, SetCursorStyle, Show};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::queue;
use crossterm::style::{
    Attribute, Color, ContentStyle, Print, SetAttribute, SetBackgroundColor, SetForegroundColor,
    SetStyle,
};
use crossterm::terminal::{Clear, ClearType};
use std::io::{self, Write};
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use vte::ansi::Color as AnsiColor;

mod bottom;
mod diff;
mod file_menu;
mod navigation;
mod output;
mod source;
use bottom::BottomBar;
use output::DebugSelection;
use source::{SourceLayout, SourcePane};

const HELP: &[&str] = &[
    concat!(
        "Flatcode ",
        env!("CARGO_PKG_VERSION"),
        " Help    Alt+? or F1    Vi :help    Shell: flatcode --licenses"
    ),
    "Ctrl+O Browse files (Tab marks files)   Ctrl+S Save   F6 Save as   Ctrl+Q Quit",
    "Alt+Left/Right Tabs   Ctrl+N New   Ctrl+W Close   F2 Standard / vi   F4 Format",
    "Click file type or encoding in the status bar   Ctrl+E Encoding   Vi :encoding",
    "Alt+N Line numbers   Alt+W Wrap lines",
    "Plain text   F4 or Ctrl+K asks for a type first   1 ProperTee   2 JSON   0 Auto",
    "Ctrl+F Find   F3/Shift+F3 Next/prev   F5 Replace all   Ctrl+K Check syntax",
    "Ctrl+P Split files   Ctrl+\\ Split current   Ctrl+L Next pane   Ctrl+D Diff",
    "Drag file tabs to reorder   Double-click to toggle side-by-side editing",
    "Ctrl+/ or Ctrl+7  Toggle line comments    Vi commands  :comment / :uncomment",
    "Ctrl+T Open/hide terminal   Ctrl+G Switch focus   Shift+PgUp/PgDn History",
    "Terminal   Drag to copy   Ctrl+V Paste   Ctrl+C Interrupt   Wheel Scroll",
    "Click Output / Terminal / Variables   Drag tab bar or Alt+Up/Down to resize",
    "Double-click the Variables tab or title to move it between bottom and right",
    "Output   Click error to jump   Double-click path to open   Drag to copy",
    "Progress   Main stays pinned   Wheel or [ / ] scroll through worker threads",
    "Selected image path   Enter Open   m New window",
    "F7 Run   F8 Debug/continue   Ctrl+F7/Ctrl+F8 Options and args   F9 Break   F12 Stop",
    "Drag vertical divider to resize panes   Alt+Shift+Left/Right Move divider",
    "F11/s Step into calls and imports   F10/n Step over   Shift+F11/o Step out",
    "Paused or after ProperTee finishes   e Evaluate   Enter Submit   Esc Back",
    "Tab Switch Output / Variables   Drag Variables to copy",
    "During or after Run   Esc Back to editor   Alt+O Focus Output   F12 Stop/close",
    "PgUp/PgDn Scroll   ←/→ Pan variables",
    "Tab  Complete word or alias::function, indent   Up/Down or Tab  Choose   Enter  Accept",
    "ProperTee .tee   Automatic diagnostics and highlighting with propertee2 --lsp",
    "ProperTee   Alt+G Definition   Alt+H or hover over a name for help   Esc Dismiss",
    "Ctrl+click / Alt+click (Option on Mac)   Go to definition or open Output path",
    "(  Show parameters   Esc  Hide hint   Alt+Shift+Up/Down  Resize bottom pane",
    "Arrows, Home/End, Page Up/Down  Move     Ctrl+Home/End  File bounds",
    "Editor   Drag to select   Shift+click or Ctrl+Alt+click to extend the selection",
    "Double-click selects a word (letters, digits, _)   Ctrl+C copies the selection",
    "Alt+M  Select with the terminal mouse, then right-click Copy   Esc  Resume editing",
    "Ctrl+A  All (input mode)   Ctrl+C/X  Copy/cut   Ctrl+V  System paste   Ctrl+Z/Y  Undo/redo",
    "Vi: v  Visual selection   Move to extend   y d c  Copy/delete/change   Esc  Cancel",
    "dw cw yw  Delete/change/copy word   ciw  Change inner word   f<char>  Find on line",
    "h j k l  Move   w b  Words   0 ^ $  Line   gg G  File   12G/12<Enter>  Line 12",
    "i a I A  Insert    o O  Open line    Esc  Return to normal",
    "x dd  Delete   12dd  Delete 12 lines   yy p  Copy/paste   u Ctrl+R  Undo/redo",
    "/  Find    n N  Repeat    :w  :wq  :q  :q!  :e path  :format  :check  :terminal",
    "Python .py   F8 debugpy   F4 Ruff   Tab with FLATCODE_PYTHON_LSP",
    "Bash .sh/.bash   Ctrl+K bash -n   Tab names   F4 shfmt   F8 debug (Python 3)",
    "tcsh .tsh/.tcsh or csh .csh   Tab names   F8 line debugger (requires Python 3)",
];

#[derive(Default)]
pub struct View {
    drag: Option<MouseDrag>,
    clicks: ClickTracker,
    first_tab: usize,
    cursor_frame: Option<navigation::CursorFrame>,
    edge_scroll: Option<EdgeScroll>,
    hover: Option<HoverTarget>,
    pub terminal_selection: bool,
    shell_offset: usize,
    shell_hint: String,
}

pub enum Update {
    None,
    Shell,
    Redraw,
    TerminalSelection(bool),
    Copy {
        text: String,
        pane: &'static str,
        image: Option<PathBuf>,
    },
    OpenImage(PathBuf),
}

// (row, column) sorts in reading order, including for a backwards drag.
type CellPosition = (u16, u16);

#[derive(PartialEq)]
enum ClickTarget {
    FileTab(usize),
    Source { tab: usize, offset: usize },
    Output(PathBuf),
    VariablesTab,
    VariablesTitle,
}

#[derive(Default)]
struct ClickTracker {
    pressed: Option<(CellPosition, ClickTarget)>,
    released: Option<(Instant, CellPosition, ClickTarget)>,
}

fn link_modifier(modifiers: KeyModifiers) -> bool {
    modifiers == KeyModifiers::CONTROL || modifiers == KeyModifiers::ALT
}

impl ClickTracker {
    // Only a complete click can start a pair. Dragging or scrolling cancels it.
    fn observe(&mut self, event: &Event) {
        match event {
            Event::Mouse(m) if m.kind == MouseEventKind::Moved => {}
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                self.pressed = None;
            }
            Event::Mouse(m) if m.kind == MouseEventKind::Up(MouseButton::Left) => {
                self.released = self
                    .pressed
                    .take()
                    .filter(|(cell, _)| *cell == (m.row, m.column))
                    .map(|(cell, target)| (Instant::now(), cell, target));
            }
            _ => *self = Self::default(),
        }
    }

    fn is_double_click(&mut self, mouse: MouseEvent, target: ClickTarget) -> bool {
        if !mouse.modifiers.is_empty() {
            return false;
        }
        // Check the interval on demand so single clicks and idle redraws never wait.
        let cell = (mouse.row, mouse.column);
        if let Some((when, at, previous)) = self.released.take() {
            if cell == at && previous == target && when.elapsed() <= Duration::from_millis(450) {
                return true;
            }
        }
        self.pressed = Some((cell, target));
        false
    }
}

struct EdgeScroll {
    pointer: CellPosition,
    step: EdgeStep,
    next: Instant,
}

struct HoverTarget {
    tab: usize,
    revision: u64,
    at: usize,
    deadline: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EdgeStep {
    Rows(isize),
    Columns(isize),
    Tabs(isize),
}

fn edge_direction(cell: u16, range: Range<usize>) -> Option<isize> {
    let cell = usize::from(cell);
    if range.is_empty() || (range.len() == 1 && cell == range.start) {
        None
    } else if cell <= range.start {
        Some(-1)
    } else if cell >= range.end - 1 {
        Some(1)
    } else {
        None
    }
}

enum SourceClick {
    FollowDefinition,
    SelectWord,
}

enum MouseDrag {
    FileTab(TabDrag),
    Source {
        anchor: usize,
        last_cell: CellPosition,
        click: Option<SourceClick>,
    },
    Terminal(Box<TerminalSelection>),
    DebugText(DebugSelection),
    SourceDivider {
        count: usize,
        boundary: usize,
        start_column: u16,
        previous_ratio: (usize, usize),
    },
    VariablesDivider {
        start_column: u16,
        previous_width: Option<usize>,
    },
    Divider {
        tab: BottomTab,
        dock_right: bool,
        start_row: usize,
        previous_height: Option<usize>,
        moved: bool,
    },
}

type GridPosition = (i32, u16);

struct TerminalSelection {
    // Negative grid lines are scrollback, so the anchor survives viewport movement.
    screen: Grid<Cell>,
    anchor: GridPosition,
    head: Option<CellPosition>,
}

impl TerminalSelection {
    fn new(screen: &Grid<Cell>, (row, col): CellPosition) -> Self {
        Self {
            screen: screen.clone(),
            anchor: (i32::from(row) - screen.display_offset() as i32, col),
            head: None,
        }
    }

    fn point(&self, (row, col): CellPosition) -> GridPosition {
        let row = usize::from(row).min(self.screen.screen_lines() - 1);
        let col = usize::from(col).min(self.screen.columns() - 1);
        (row as i32 - self.screen.display_offset() as i32, col as u16)
    }

    fn range(&self, head: CellPosition) -> Range<GridPosition> {
        let anchor = self.anchor;
        let head = self.point(head);
        let (start_row, mut start_col) = anchor.min(head);
        let (end_row, end_col) = anchor.max(head);
        let start = &self.screen[Line(start_row)][Column(usize::from(start_col))];
        if start.flags.contains(Flags::WIDE_CHAR_SPACER) {
            start_col = start_col.saturating_sub(1);
        }
        let end = &self.screen[Line(end_row)][Column(usize::from(end_col))];
        let width = 1 + u16::from(end.flags.contains(Flags::WIDE_CHAR));
        let after_end = end_col
            .saturating_add(width)
            .min(self.screen.columns() as u16);
        (start_row, start_col)..(end_row, after_end)
    }

    fn text(&self, end: CellPosition) -> Option<String> {
        if self.head.is_none() && self.point(end) == self.anchor {
            return None;
        }
        let range = self.range(end);
        let (start_row, start_col) = range.start;
        let (end_row, end_col) = range.end;
        let mut text = String::new();
        for y in start_row..=end_row {
            let row = &self.screen[Line(y)];
            let start = if y == start_row {
                usize::from(start_col)
            } else {
                0
            };
            let end = if y == end_row {
                usize::from(end_col)
            } else {
                self.screen.columns()
            };
            let end = end.min(row.line_length().0);
            for cell in &row[Column(start.min(end))..Column(end)] {
                if !cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    // Tabs are displayed as a span of blank cells in the pane.
                    text.push(if cell.c == '\t' { ' ' } else { cell.c });
                    text.extend(cell.zerowidth().into_iter().flatten());
                }
            }
            if y != end_row
                && !row[self.screen.last_column()]
                    .flags
                    .contains(Flags::WRAPLINE)
            {
                text.push('\n');
            }
        }
        (!text.is_empty()).then_some(text)
    }
}

struct PaneLayout {
    source: SourceLayout,
    variables: Range<usize>, // right-hand columns, excluding the divider
    bottom: Range<usize>,    // one shared title and body
    bar: Option<BottomBar>,
    output: Range<usize>, // log rows below the title and progress
}

impl PaneLayout {
    fn tab(&self) -> Option<BottomTab> {
        self.bar.as_ref().map(|bar| bar.active)
    }

    fn debug_text_area(&self, pane: DebugPane, width: u16) -> (Range<usize>, Range<usize>) {
        let columns = 0..usize::from(width);
        match pane {
            DebugPane::Variables if !self.variables.is_empty() => (
                self.source.rows.start + 1..self.source.rows.end,
                self.variables.clone(),
            ),
            DebugPane::Variables if self.tab() == Some(BottomTab::Variables) => {
                (self.bottom.start + 1..self.bottom.end, columns)
            }
            DebugPane::Variables => (0..0, 0..0),
            DebugPane::Output => (self.output.clone(), columns),
        }
    }

    fn new(e: &mut Editor, (width, height): (u16, u16)) -> Self {
        let width = usize::from(width);
        let body = e.body_rows(height);
        let bar = BottomBar::new(e, width);
        let rows = if bar.is_some() {
            e.pane_height(height)
        } else {
            0
        };
        let bottom = body.end - rows..body.end;
        let output = if bar.as_ref().is_some_and(|b| b.active == BottomTab::Output) {
            let progress = e
                .visible_execution()
                .map_or(0, |run| run.progress_height(rows));
            (bottom.start + 1 + progress).min(bottom.end)..bottom.end
        } else {
            0..0
        };
        let variables = width - e.variables_width(width)..width;
        let source_width = variables.start - usize::from(!variables.is_empty());
        Self {
            source: SourceLayout::new(e, source_width, body.start..bottom.start),
            variables,
            bottom,
            bar,
            output,
        }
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
    highlighted_text(out, s, left, width, 0..0)
}

fn highlighted_text(
    out: &mut impl Write,
    s: &str,
    left: usize,
    width: usize,
    selected: Range<usize>,
) -> io::Result<usize> {
    let mut col = 0;
    let right = left + width;
    let mut reversed = false;
    for (byte, g) in s.grapheme_indices(true) {
        if col >= right {
            break;
        }
        let size = cell_width(g, col);
        let next = col + size;
        let visible = next.min(right).saturating_sub(col.max(left));
        if visible > 0 {
            let active = selected.contains(&byte);
            if active != reversed {
                let style = if active {
                    Attribute::Reverse
                } else {
                    Attribute::NoReverse
                };
                queue!(out, SetAttribute(style))?;
                reversed = active;
            }
            glyph(out, g, size, visible)?
        }
        col = next;
    }
    // A selected line break occupies one cell, including on an empty line.
    if selected.contains(&s.len()) && (left..right).contains(&col) {
        queue!(out, SetAttribute(Attribute::Reverse))?;
        out.write_all(b" ")?;
        col += 1;
        reversed = true;
    }
    if reversed {
        queue!(out, SetAttribute(Attribute::NoReverse))?;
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

fn draw_status(out: &mut impl Write, e: &Editor, size: (u16, u16), col: usize) -> io::Result<()> {
    let width = usize::from(size.0);
    let total_body = usize::from(size.1).saturating_sub(2);
    let b = &e.buffer;
    clear_row(out, total_body)?;
    queue!(out, SetAttribute(Attribute::Reverse))?;
    let name = e
        .file
        .path
        .as_ref()
        .map_or_else(|| "[untitled]".into(), |p| p.to_string_lossy());
    let dirty = if e.file.dirty(b.text()) { " [+]" } else { "" };
    let split = if e.file_panes {
        format!(" [Pane {}/{}]", e.active_tab() + 1, e.tabs().len())
    } else {
        match b.split_side() {
            Some(Side::Left) => " [Split Left]",
            Some(Side::Right) => " [Split Right]",
            None => "",
        }
        .to_owned()
    };
    let status = format!(
        " {}{dirty}{split}  {name}",
        e.focused_execution()
            .map_or(e.mode.label(), |r| r.kind.name())
    );
    let position = file_menu::status_tail(e, width, col).text;
    let room = width.saturating_sub(position.len());
    let used = text(out, &status, 0, room)?;
    write!(out, "{:pad$}", "", pad = room - used)?;
    if room < width {
        text(out, &position, 0, width - room)?;
    }
    Ok(())
}

fn browser_row(
    out: &mut impl Write,
    browser: &FileBrowser,
    row: usize,
    list_rows: usize,
    width: usize,
) -> io::Result<()> {
    if row == 0 {
        let title = match browser.purpose {
            BrowserPurpose::Open => "Open file  ",
            BrowserPurpose::Split => "Open in vertical split  ",
            BrowserPurpose::Compare => "Compare with  ",
        };
        let label = text(out, title, 0, width)?;
        let path = browser.directory.to_string_lossy();
        let room = width - label;
        text(out, &path, display_width(&path).saturating_sub(room), room)?;
        return Ok(());
    }
    let index = browser.first_visible(list_rows) + row - 1;
    if let Some(entry) = browser.entries.get(index) {
        let prefix = if index == browser.selected && browser.input.value.is_empty() {
            queue!(out, SetAttribute(Attribute::Reverse))?;
            "> "
        } else {
            "  "
        };
        let suffix = if entry.is_dir {
            "/"
        } else if entry.marked {
            " [x]"
        } else {
            ""
        };
        text(
            out,
            &format!("{prefix}{}{suffix}", entry.name.to_string_lossy()),
            0,
            width,
        )?;
    }
    Ok(())
}

fn input_line(out: &mut impl Write, label: &str, input: &Input, width: usize) -> io::Result<usize> {
    let value = format!("{label}{}", input.value);
    let x = display_width(label) + display_width(&input.value[..input.cursor]);
    let left = (x + 1).saturating_sub(width);
    text(out, &value, left, width)?;
    Ok(x - left)
}

struct TabDrag {
    origin: usize,
    current: usize,
    start_column: u16,
    double_click: bool,
}

impl TabDrag {
    fn move_to(&mut self, e: &mut Editor, target: usize) -> bool {
        // A debugger stop can focus a different document during a drag.
        if self.current != e.active_tab() || !e.move_active_tab(target) {
            return false;
        }
        self.current = target;
        true
    }

    fn update(
        &mut self,
        e: &mut Editor,
        mouse: MouseEvent,
        width: u16,
        source: &SourceLayout,
        first_tab: usize,
    ) -> bool {
        let released = matches!(mouse.kind, MouseEventKind::Up(_));
        if self.current != e.active_tab() || source.rows.start == 0 {
            return false;
        }
        if !released {
            self.double_click = false;
        }
        if mouse.row != 0 || mouse.column >= width {
            return released && self.move_to(e, self.origin);
        }
        // Selecting a tab can change pane widths. A stationary click must never
        // move a file, even if a different title is now under the pointer.
        if self.current == self.origin && mouse.column == self.start_column {
            if self.double_click {
                e.toggle_file_panes();
                return true;
            }
            return false;
        }
        let target = if e.file_panes {
            source.hit(mouse.column).map_or(self.current, |p| p.tab)
        } else {
            let tabs = TabBar::new(e, usize::from(width), first_tab);
            tabs.at(usize::from(mouse.column)).unwrap_or(tabs.end - 1)
        };
        self.move_to(e, target)
    }
}

struct TabBar {
    first: usize,
    end: usize,
    slot: usize,
}

impl TabBar {
    fn new(editor: &Editor, width: usize, first: usize) -> Self {
        let total = editor.tabs().len();
        let slot = (width / total).clamp(12, 26).min(width).max(1);
        let count = (width / slot).clamp(1, total);
        // Keep the clicked tab under the pointer even if only some tabs fit.
        let active = editor.active_tab();
        let first = first.clamp(
            (active + 1).saturating_sub(count),
            active.min(total - count),
        );
        Self {
            first,
            end: first + count,
            slot,
        }
    }

    fn at(&self, col: usize) -> Option<usize> {
        let index = self.first + col / self.slot;
        (index < self.end).then_some(index)
    }

    fn draw(&self, out: &mut impl Write, editor: &Editor) -> io::Result<()> {
        clear_row(out, 0)?;
        for index in self.first..self.end {
            draw_tab(out, editor, index, self.slot)?;
        }
        Ok(())
    }
}

fn draw_tab(out: &mut impl Write, editor: &Editor, index: usize, width: usize) -> io::Result<()> {
    let doc = &editor.tabs()[index];
    let name = doc
        .file
        .path
        .as_deref()
        .and_then(|p| p.file_name())
        .map_or_else(|| "[untitled]".into(), |name| name.to_string_lossy());
    let dirty = if doc.dirty() { "*" } else { "" };
    let label = format!("{}{dirty} {name}", index + 1);
    if index == editor.active_tab() {
        queue!(out, SetAttribute(Attribute::Reverse))?;
    }
    let used = text(out, &label, 0, width.saturating_sub(1).max(1))?;
    write!(out, "{:pad$}", "", pad = width - used)?;
    queue!(out, SetAttribute(Attribute::Reset))
}

fn completion_menu(
    out: &mut impl Write,
    c: &Completion,
    cursor: (usize, usize),
    pane: &SourcePane,
    rows: &Range<usize>,
) -> io::Result<()> {
    let (col, row) = cursor;
    let needed = c.choices.len().min(6);
    let below = rows.end - row - 1;
    let above = row - rows.start;
    let opens_below = below >= needed || below >= above;
    let count = needed.min(if opens_below { below } else { above });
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
        .min(pane.width);
    let x = col.min(pane.x + pane.width - menu_width).max(pane.x);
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

fn signature_hint(
    out: &mut impl Write,
    hint: &Signature,
    anchor: (usize, usize),
    pane: &SourcePane,
    rows: &Range<usize>,
    (width, height): (usize, usize),
    colors: bool,
) -> io::Result<()> {
    let (column, row) = anchor;
    let needed = display_width(&hint.label) + 2;
    // On a short screen or in a narrow split, use the shortcut row instead
    // of covering the current line or overflowing into the next pane.
    let available = if rows.len() > 1 && needed <= pane.width {
        let y = if row + 1 < rows.end { row + 1 } else { row - 1 };
        let x = column.clamp(pane.x, pane.x + pane.width - needed);
        queue!(out, MoveTo(x as u16, y as u16))?;
        needed
    } else {
        clear_row(out, height - 1)?;
        width
    };
    if colors {
        queue!(
            out,
            SetBackgroundColor(Color::DarkBlue),
            SetForegroundColor(Color::White)
        )?;
    } else {
        queue!(out, SetAttribute(Attribute::Bold))?;
    }
    let pad = usize::from(available >= 3);
    let content = available - 2 * pad;
    let left = display_width(&hint.label[..hint.active.end]).saturating_sub(content);
    write!(out, "{:pad$}", "")?;
    highlighted_text(out, &hint.label, left, content, hint.active.clone())?;
    write!(out, "{:pad$}", "")?;
    queue!(out, SetAttribute(Attribute::Reset))
}

// Wrap by display cells, preferring whitespace and preserving combining sequences.
fn hover_lines(message: &str, width: usize, limit: usize) -> Vec<&str> {
    let mut lines = Vec::new();
    for mut rest in message.lines() {
        loop {
            let mut cells = 0;
            let mut space = None;
            let mut end = rest.len();
            for (byte, g) in rest.grapheme_indices(true) {
                if byte > 0 && g.trim().is_empty() {
                    space = Some(byte);
                }
                cells += cell_width(g, cells);
                if byte > 0 && cells > width {
                    end = space.unwrap_or(byte);
                    break;
                }
            }
            lines.push(rest[..end].trim_end());
            if lines.len() >= limit {
                return lines;
            }
            rest = rest[end..].trim_start();
            if rest.is_empty() {
                break;
            }
        }
    }
    lines
}

fn hover_popup(
    out: &mut impl Write,
    message: &str,
    (col, row): (usize, usize),
    pane: &SourcePane,
    rows: &Range<usize>,
    (width, height): (usize, usize),
    colors: bool,
) -> io::Result<()> {
    let above = row - rows.start;
    let below = rows.end - row - 1;
    if rows.len() < 2 || pane.width < 10 {
        clear_row(out, height - 1)?;
        text(out, message.lines().next().unwrap_or_default(), 0, width)?;
        return Ok(());
    }
    let max_width = (pane.width - 2).min(68);
    let limit = above.max(below).min(8);
    let mut lines = hover_lines(message, max_width, limit + 1);
    let clipped = lines.len() > limit;
    lines.truncate(limit);
    let content = lines
        .iter()
        .map(|s| display_width(s))
        .max()
        .unwrap_or(0)
        .min(max_width);
    if content == 0 {
        return Ok(());
    }
    let x = col.min(pane.x + pane.width - content - 2);
    let y = if below >= lines.len() {
        row + 1
    } else {
        row - lines.len()
    };
    for (i, line) in lines.iter().enumerate() {
        queue!(out, MoveTo(x as u16, (y + i) as u16))?;
        if colors {
            queue!(
                out,
                SetBackgroundColor(Color::DarkBlue),
                SetForegroundColor(Color::White)
            )?;
        } else {
            queue!(out, SetAttribute(Attribute::Reverse))?;
        }
        if i == 0 {
            queue!(out, SetAttribute(Attribute::Bold))?;
        }
        write!(out, " ")?;
        let truncate = clipped && i + 1 == lines.len();
        let used = text(out, line, 0, content - usize::from(truncate))?;
        if truncate {
            write!(out, "…")?;
        }
        write!(
            out,
            "{:pad$}",
            "",
            pad = content + 1 - used - usize::from(truncate)
        )?;
        queue!(out, SetAttribute(Attribute::Reset))?;
    }
    Ok(())
}

fn shell_row(screen: &Grid<Cell>, y: usize) -> &Row<Cell> {
    &screen[Line(y as i32 - screen.display_offset() as i32)]
}

fn shell_style(cell: &Cell, colors: bool) -> ContentStyle {
    let mut style = ContentStyle::new();
    if colors {
        let color = |c| match c {
            AnsiColor::Named(name) => u8::try_from(name as usize).ok().map(Color::AnsiValue),
            AnsiColor::Indexed(i) => Some(Color::AnsiValue(i)),
            AnsiColor::Spec(rgb) => Some(Color::Rgb {
                r: rgb.r,
                g: rgb.g,
                b: rgb.b,
            }),
        };
        style.foreground_color = color(cell.fg);
        style.background_color = color(cell.bg);
    }
    for (flag, attr) in [
        (Flags::BOLD, Attribute::Bold),
        (Flags::DIM, Attribute::Dim),
        (Flags::ITALIC, Attribute::Italic),
        (Flags::ALL_UNDERLINES, Attribute::Underlined),
        (Flags::INVERSE, Attribute::Reverse),
        (Flags::HIDDEN, Attribute::Hidden),
        (Flags::STRIKEOUT, Attribute::CrossedOut),
    ] {
        if cell.flags.intersects(flag) {
            style.attributes.set(attr);
        }
    }
    style
}

fn shell_hint(message: &str) -> &str {
    if message.is_empty() {
        "Ctrl+T Hide terminal  Drag to copy  Ctrl+V Paste  Wheel/Shift+PgUp/PgDn Scroll  exit Close shell"
    } else {
        message
    }
}

fn shell_caret(
    shell: &crate::shell::Shell,
    rows: &Range<usize>,
    width: usize,
) -> Option<(usize, usize)> {
    let (x, y) = shell.cursor().filter(|_| rows.len() > 1)?;
    Some((x.min(width - 1), rows.start + 1 + y.min(rows.len() - 2)))
}

fn draw_shell(
    out: &mut impl Write,
    screen: &Grid<Cell>,
    selected: Option<Range<GridPosition>>,
    rows: &Range<usize>,
    width: usize,
    colors: bool,
) -> io::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    for (row, y) in (rows.start + 1..rows.end)
        .enumerate()
        .take(screen.screen_lines())
    {
        draw_shell_row(out, screen, row, y, width, colors, selected.as_ref())?;
    }
    Ok(())
}

fn draw_shell_row(
    out: &mut impl Write,
    screen: &Grid<Cell>,
    row: usize,
    y: usize,
    width: usize,
    colors: bool,
    selected: Option<&Range<GridPosition>>,
) -> io::Result<()> {
    let mut grapheme = String::new();
    clear_row(out, y)?;
    let mut style = ContentStyle::new();
    for (col, cell) in shell_row(screen, row)[..].iter().take(width).enumerate() {
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        let mut next = shell_style(cell, colors);
        if selected
            .is_some_and(|r| r.contains(&(row as i32 - screen.display_offset() as i32, col as u16)))
        {
            next.attributes.toggle(Attribute::Reverse);
        }
        if next != style {
            queue!(out, SetAttribute(Attribute::Reset), SetStyle(next))?;
            style = next;
        }
        if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            || (cell.c == ' ' && cell.zerowidth().is_none())
        {
            out.write_all(b" ")?;
        } else {
            grapheme.clear();
            grapheme.push(cell.c);
            grapheme.extend(cell.zerowidth().into_iter().flatten());
            let cells = 1 + usize::from(cell.flags.contains(Flags::WIDE_CHAR));
            glyph(out, &grapheme, cells, cells.min(width - col))?;
        }
    }
    Ok(())
}

fn draw_variables(
    out: &mut impl Write,
    run: &Execution,
    panes: &PaneLayout,
    shell_focused: bool,
    width: u16,
    selection: Option<&DebugSelection>,
) -> io::Result<()> {
    let (rows, cols) = panes.debug_text_area(DebugPane::Variables, width);
    let right = !panes.variables.is_empty();
    if right && !panes.source.rows.is_empty() {
        queue!(
            out,
            SetAttribute(Attribute::Reset),
            MoveTo((cols.start - 1) as u16, panes.source.rows.start as u16),
            Print("│"),
            SetAttribute(Attribute::Reverse)
        )?;
        let title = if run.pane == DebugPane::Variables && !shell_focused {
            "Variables [focus]"
        } else {
            "Variables"
        };
        let used = text(out, title, 0, cols.len())?;
        write!(out, "{:pad$}", "", pad = cols.len() - used)?;
    }
    let first = run.first_row(DebugPane::Variables, rows.len());
    for (i, y) in rows.enumerate() {
        if right {
            queue!(
                out,
                SetAttribute(Attribute::Reset),
                MoveTo((cols.start - 1) as u16, y as u16),
                Print("│")
            )?;
        } else {
            clear_row(out, y)?;
        }
        if let Some(selection) = selection {
            selection.draw_row(out, i)?;
        } else if let Some(line) = run.variables().get(first + i) {
            text(out, line, run.variables_left, cols.len())?;
        } else if i == 0 && !right && run.inspector().is_none() {
            let hint = if run.can_evaluate() {
                "Loading variables..."
            } else {
                "Variables available when paused"
            };
            text(out, hint, 0, cols.len())?;
        }
    }
    Ok(())
}

fn draw_output(
    out: &mut impl Write,
    run: &Execution,
    selection: Option<&DebugSelection>,
    panes: &PaneLayout,
    width: usize,
    colors: bool,
) -> io::Result<()> {
    let pane = &panes.bottom;
    if pane.is_empty() {
        return Ok(());
    }
    let mut y = pane.start + 1;
    let compact = y == panes.output.start;
    let workers = run.visible_workers(pane.len());
    let mut progress_row = |label: &str, message: &str, ended: bool| -> io::Result<()> {
        clear_row(out, y)?;
        if colors {
            queue!(
                out,
                SetForegroundColor(if ended { Color::DarkGrey } else { Color::Cyan })
            )?;
        }
        let prefix = if y == pane.start + 1 {
            "Progress  "
        } else {
            "          "
        };
        let suffix = if ended && width >= 32 {
            "  [ended]"
        } else {
            ""
        };
        let content = format!("{prefix}{label}  {message}");
        let cells = width - suffix.len();
        if display_width(&content) > cells {
            text(out, &content, 0, cells.saturating_sub(1))?;
            write!(out, "…")?;
        } else {
            text(out, &content, 0, cells)?;
        }
        write!(out, "{suffix}")?;
        y += 1;
        Ok(())
    };
    if let Some(main) = run.progress.main.as_deref().filter(|_| !compact) {
        progress_row("main", main, false)?;
    }
    for row in &run.progress.workers[workers] {
        progress_row(
            &format!("T{}  {}", row.id, row.key),
            &row.message,
            row.ended,
        )?;
    }
    let first = run.first_row(DebugPane::Output, panes.output.len());
    for (i, y) in panes.output.clone().enumerate() {
        clear_row(out, y)?;
        if let Some(selection) = selection {
            selection.draw_row(out, i)?;
        } else if let Some((line, span)) = run.output.segment(first + i) {
            text(out, &run.output[line][span], 0, width)?;
        }
    }
    Ok(())
}

impl View {
    fn can_hover(&self, e: &Editor) -> bool {
        !self.terminal_selection
            && self.drag.is_none()
            && matches!(e.panel, Panel::Editing)
            && e.diff.is_none()
            && !e.shell_focused()
            && e.focused_execution().is_none()
            && e.completion.is_none()
            && e.signature.is_none()
            && e.buffer.selection().is_none()
            && e.language() == Language::ProperTee
    }

    fn hover_target(
        &self,
        e: &mut Editor,
        mouse: MouseEvent,
        size: (u16, u16),
    ) -> Option<(usize, Range<usize>)> {
        if !mouse.modifiers.is_empty() || !self.can_hover(e) {
            return None;
        }
        let layout = PaneLayout::new(e, size).source;
        let pane = layout.active();
        if !layout.rows.contains(&usize::from(mouse.row))
            || !(pane.x..pane.x + pane.width).contains(&usize::from(mouse.column))
        {
            return None;
        }
        let (at, on_text) = pane.hit(&e.buffer, (mouse.row, mouse.column), &layout.rows);
        if !on_text {
            return None;
        }
        Some((at, e.propertee()?.symbol_range(e.buffer.text(), at)?))
    }

    fn mouse_hover(&mut self, e: &mut Editor, mouse: MouseEvent, size: (u16, u16)) -> Update {
        self.hover = None;
        if let Some((at, range)) = self.hover_target(e, mouse, size) {
            // Moving within the displayed name keeps its help open.
            if e.hover().is_some_and(|(byte, _)| range.contains(&byte)) {
                return Update::None;
            }
            self.hover = Some(HoverTarget {
                tab: e.active_tab(),
                revision: e.buffer.revision,
                at,
                deadline: Instant::now() + Duration::from_millis(500),
            });
        }
        if e.clear_hover() {
            Update::Redraw
        } else {
            Update::None
        }
    }

    pub fn tick_hover(&mut self, e: &mut Editor, now: Instant) -> bool {
        let Some(target) = self.hover.take_if(|h| now >= h.deadline) else {
            return false;
        };
        if target.tab != e.active_tab()
            || target.revision != e.buffer.revision
            || !self.can_hover(e)
        {
            return false;
        }
        e.show_hover(target.at);
        e.hover().is_some()
    }

    fn selection_area(
        &self,
        panes: &PaneLayout,
        width: u16,
    ) -> Option<(Range<usize>, Range<usize>)> {
        match self.drag.as_ref()? {
            MouseDrag::FileTab(_) => Some((0..1, 0..usize::from(width))),
            MouseDrag::Source { .. } => {
                let pane = panes.source.active();
                Some((panes.source.rows.clone(), pane.x..pane.x + pane.width))
            }
            MouseDrag::DebugText(s) => Some(panes.debug_text_area(s.pane(), width)),
            MouseDrag::Terminal(_) => Some((
                panes.bottom.start + 1..panes.bottom.end,
                0..usize::from(width),
            )),
            _ => None,
        }
    }

    fn track_edge(&mut self, pointer: CellPosition, panes: &PaneLayout, width: u16) {
        let direction = self.selection_area(panes, width).and_then(|(rows, cols)| {
            if matches!(self.drag, Some(MouseDrag::FileTab(_))) {
                return if pointer.0 == 0 {
                    edge_direction(pointer.1, cols).map(EdgeStep::Tabs)
                } else {
                    None
                };
            }
            let vertical = edge_direction(pointer.0, rows).map(EdgeStep::Rows);
            if let Some(MouseDrag::DebugText(s)) = &self.drag {
                if s.pane() == DebugPane::Variables {
                    let horizontal = edge_direction(pointer.1, cols).map(EdgeStep::Columns);
                    // A sideways drag on the first or last row stays on that row.
                    if s.started_on_row(pointer.0) {
                        return horizontal.or(vertical);
                    }
                    return vertical.or(horizontal);
                }
            }
            vertical
        });
        match direction {
            Some(step) => {
                if let Some(scroll) = self.edge_scroll.as_mut().filter(|s| s.step == step) {
                    scroll.pointer = pointer;
                } else {
                    self.edge_scroll = Some(EdgeScroll {
                        pointer,
                        step,
                        next: Instant::now() + Duration::from_millis(250),
                    });
                }
            }
            None => self.edge_scroll = None,
        }
    }

    pub fn poll_interval(&self, background: Option<Duration>) -> Option<Duration> {
        let now = Instant::now();
        let drag = self
            .edge_scroll
            .as_ref()
            .map(|s| s.next.saturating_duration_since(now));
        let hover = self
            .hover
            .as_ref()
            .map(|h| h.deadline.saturating_duration_since(now));
        background.into_iter().chain(drag).chain(hover).min()
    }

    pub fn tick_selection(&mut self, e: &mut Editor, size: (u16, u16), now: Instant) -> bool {
        let Some(scroll) = &self.edge_scroll else {
            return false;
        };
        if now < scroll.next {
            return false;
        }
        let (pointer, step) = (scroll.pointer, scroll.step);
        let panes = PaneLayout::new(e, size);
        let changed = self
            .selection_area(&panes, size.0)
            .is_some_and(|(rows, cols)| {
                if rows.is_empty() || cols.is_empty() {
                    return false;
                }
                let at = (
                    usize::from(pointer.0).clamp(rows.start, rows.end - 1) as u16,
                    usize::from(pointer.1).clamp(cols.start, cols.end - 1) as u16,
                );
                match step {
                    EdgeStep::Tabs(delta) => match &mut self.drag {
                        Some(MouseDrag::FileTab(tab)) => {
                            tab.move_to(e, tab.current.saturating_add_signed(delta))
                        }
                        _ => false,
                    },
                    EdgeStep::Rows(delta) => self.scroll_selection(e, &panes, at, delta),
                    EdgeStep::Columns(delta) => match (&mut self.drag, e.current_execution_mut()) {
                        (Some(MouseDrag::DebugText(s)), Some(run)) => s.pan(run, at, delta),
                        _ => false,
                    },
                }
            });
        self.edge_scroll = changed.then_some(EdgeScroll {
            pointer,
            step,
            next: now + Duration::from_millis(80),
        });
        changed
    }

    fn scroll_selection(
        &mut self,
        e: &mut Editor,
        panes: &PaneLayout,
        at: CellPosition,
        delta: isize,
    ) -> bool {
        match &mut self.drag {
            Some(MouseDrag::Source {
                anchor,
                last_cell,
                click,
            }) => {
                let pane = panes.source.active();
                if !pane.scroll(&mut e.buffer, delta, panes.source.rows.len()) {
                    return false;
                }
                *click = None;
                let head = pane.drag_offset(&e.buffer, at, &panes.source.rows, *anchor);
                e.select_source(*anchor, head);
                *last_cell = at;
                e.buffer.view.viewport.cursor_when_scrolled = Some(e.buffer.cursor());
            }
            Some(MouseDrag::DebugText(selection)) => {
                return e
                    .current_execution_mut()
                    .is_some_and(|run| selection.scroll(run, at, delta));
            }
            Some(MouseDrag::Terminal(selection)) => {
                let before = selection.screen.display_offset();
                selection
                    .screen
                    .scroll_display(alacritty_terminal::grid::Scroll::Delta(-delta as i32));
                let after = selection.screen.display_offset();
                if before == after {
                    return false;
                }
                selection.head = Some(((usize::from(at.0) - panes.bottom.start - 1) as u16, at.1));
                if let Some(shell) = &mut e.shell {
                    shell.scroll_history(before as isize - after as isize);
                }
            }
            _ => return false,
        }
        true
    }

    pub fn handle(&mut self, e: &mut Editor, event: Event, size: (u16, u16)) -> Update {
        if matches!(event, Event::Key(k) if k.kind == KeyEventKind::Release) {
            return Update::None;
        }
        // Win32 reports AltGr as Ctrl+Alt, including for printable braces
        // and other symbols on international keyboard layouts.
        #[cfg(windows)]
        let event = match event {
            Event::Key(mut key)
                if key
                    .modifiers
                    .contains(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && matches!(key.code, KeyCode::Char(c) if !c.is_control() && !c.is_ascii_alphanumeric()) =>
            {
                key.modifiers
                    .remove(KeyModifiers::CONTROL | KeyModifiers::ALT);
                Event::Key(key)
            }
            other => other,
        };
        self.clicks.observe(&event);
        if !matches!(event, Event::Mouse(mouse) if mouse.kind == MouseEventKind::Drag(MouseButton::Left))
        {
            self.edge_scroll = None;
        }
        if let Event::Mouse(mouse) = event {
            if mouse.kind == MouseEventKind::Moved {
                return self.mouse_hover(e, mouse, size);
            }
        }
        self.hover = None;
        let closed = matches!(
            event,
            Event::Mouse(_) | Event::Resize(..) | Event::FocusLost
        ) && e.clear_hover();
        match self.handle_event(e, event, size) {
            Update::None | Update::Shell if closed => Update::Redraw,
            update => update,
        }
    }

    fn handle_event(&mut self, e: &mut Editor, event: Event, size: (u16, u16)) -> Update {
        let toggle_mouse = matches!(event, Event::Key(k) if k.kind == KeyEventKind::Press
            && k.code == KeyCode::Char('m') && k.modifiers == KeyModifiers::ALT);
        if self.terminal_selection {
            if toggle_mouse
                || matches!(event, Event::Key(k) if k.kind == KeyEventKind::Press && k.code == KeyCode::Esc)
            {
                self.terminal_selection = false;
                return Update::TerminalSelection(false);
            }
            return Update::None;
        }
        if toggle_mouse
            && e.diff.is_none()
            && !e.shell_focused()
            && matches!(e.panel, Panel::Editing)
        {
            self.drag = None;
            e.clear_hover();
            self.terminal_selection = true;
            return Update::TerminalSelection(true);
        }
        if e.diff.is_some() {
            self.drag = None;
            if matches!(event, Event::Mouse(mouse) if !matches!(mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown | MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight))
            {
                return Update::None;
            }
            e.handle(
                event,
                crate::diff::Diff::page(size.1),
                crate::clipboard::read,
            );
            return Update::Redraw;
        }
        let panes = PaneLayout::new(e, size);
        // Use the keyboard edit path so a click that formats text also refreshes
        // the lexer, cursor and language server for the new buffer revision.
        let event = match (&e.panel, event) {
            (Panel::FileMenu(prompt), Event::Mouse(mouse)) => {
                let menu = file_menu::Menu::new(*prompt, size.0.into(), &panes.source.rows);
                let Some(key) = menu.mouse_key(mouse) else {
                    return Update::None;
                };
                Event::Key(KeyEvent::new(key, KeyModifiers::NONE))
            }
            (_, event) => event,
        };
        if let Event::Mouse(mouse) = event {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && matches!(e.panel, Panel::Editing)
                && size.1.checked_sub(2) == Some(mouse.row)
            {
                let tail = file_menu::status_tail(e, size.0.into(), e.buffer.column());
                if let Some(action) = tail.action_at(mouse.column.into()) {
                    self.drag = None;
                    e.request_file_action(action);
                    return Update::Redraw;
                }
            }
            // A file-pane divider also runs through the aligned file tabs.
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && matches!(e.panel, Panel::Editing)
                && (panes.source.rows.contains(&usize::from(mouse.row))
                    || (e.file_panes && usize::from(mouse.row) < panes.source.rows.start))
            {
                if let Some(boundary) = panes.source.divider_at(mouse.column) {
                    let count = panes.source.count();
                    self.drag = Some(MouseDrag::SourceDivider {
                        count,
                        boundary,
                        start_column: mouse.column,
                        previous_ratio: e.divider_ratio(count, boundary),
                    });
                    return Update::Redraw;
                }
            }
            if usize::from(mouse.row) < panes.source.rows.start
                && mouse.column < size.0
                && matches!(e.panel, Panel::Editing)
            {
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        let tab = if e.file_panes {
                            panes.source.hit(mouse.column).map(|pane| pane.tab)
                        } else {
                            TabBar::new(e, usize::from(size.0), self.first_tab)
                                .at(usize::from(mouse.column))
                        };
                        if let Some(index) = tab {
                            self.drag = None;
                            e.focus_shell(false);
                            e.select_tab(index);
                            if mouse.modifiers.is_empty() {
                                self.drag = Some(MouseDrag::FileTab(TabDrag {
                                    origin: index,
                                    current: index,
                                    start_column: mouse.column,
                                    double_click: self
                                        .clicks
                                        .is_double_click(mouse, ClickTarget::FileTab(index)),
                                }));
                            }
                            return Update::Redraw;
                        }
                    }
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        if self.drag.is_none() =>
                    {
                        e.focus_shell(false);
                        e.cycle_tab(mouse.kind == MouseEventKind::ScrollDown);
                        return Update::Redraw;
                    }
                    _ => {}
                }
            }
            if let Panel::Browser(browser) = &mut e.panel {
                let rows = panes.source.rows.len().saturating_sub(1);
                let row = usize::from(mouse.row);
                if mouse.column >= size.0 || !(1..=rows).contains(&row) {
                    return Update::None;
                }
                match mouse.kind {
                    MouseEventKind::ScrollUp => browser.move_by(-3),
                    MouseEventKind::ScrollDown => browser.move_by(3),
                    MouseEventKind::Down(MouseButton::Left) => {
                        let index = browser.first_visible(rows) + row - 1;
                        if index >= browser.entries.len() {
                            return Update::None;
                        }
                        browser.select(index);
                        if link_modifier(mouse.modifiers)
                            && browser.purpose != BrowserPurpose::Compare
                        {
                            browser.toggle_mark();
                        } else {
                            e.open_browser_entry(false);
                        }
                    }
                    _ => return Update::None,
                }
                return Update::Redraw;
            }
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && mouse.column < size.0
                && usize::from(mouse.row) >= panes.source.rows.start
                && e.select_argument_at(
                    usize::from(mouse.row) - panes.source.rows.start,
                    panes.source.rows.len(),
                    size.1.checked_sub(1) == Some(mouse.row),
                )
            {
                return Update::Redraw;
            }
            let delta = match mouse.kind {
                MouseEventKind::ScrollUp => -3,
                MouseEventKind::ScrollDown => 3,
                _ => {
                    let update = self.mouse_button(e, mouse, size.0, &panes);
                    if mouse.kind == MouseEventKind::Drag(MouseButton::Left) {
                        self.track_edge((mouse.row, mouse.column), &panes, size.0);
                    }
                    return update;
                }
            };
            if let Some((rows, cols)) = self.selection_area(&panes, size.0) {
                return if rows.contains(&usize::from(mouse.row))
                    && cols.contains(&usize::from(mouse.column))
                    && self.scroll_selection(e, &panes, (mouse.row, mouse.column), delta)
                {
                    Update::Redraw
                } else {
                    Update::None
                };
            }
            let canceled = self.drag.take().is_some();
            return if self.wheel(e, mouse, size.0, &panes, delta) || canceled {
                Update::Redraw
            } else {
                Update::None
            };
        }
        let input = matches!(event, Event::Key(k) if k.kind != KeyEventKind::Release)
            || matches!(event, Event::Paste(_));
        let shell_focused = e.shell_focused();
        let had_drag = self.drag.is_some();
        if input || matches!(event, Event::Resize(..) | Event::FocusLost) {
            if let (Some(drag), Event::Key(key)) = (self.drag.take(), &event) {
                match (key.code, drag) {
                    (KeyCode::Esc, drag) => {
                        match drag {
                            MouseDrag::FileTab(mut tab) => {
                                tab.move_to(e, tab.origin);
                            }
                            MouseDrag::Source { anchor, .. } => e.select_source(anchor, anchor),
                            MouseDrag::SourceDivider {
                                count,
                                boundary,
                                previous_ratio,
                                ..
                            } => {
                                e.set_divider_ratio(count, boundary, previous_ratio);
                            }
                            MouseDrag::VariablesDivider { previous_width, .. } => {
                                e.preferred_variables_cols = previous_width;
                            }
                            MouseDrag::Divider {
                                previous_height, ..
                            } => {
                                e.set_pane_preference(previous_height);
                            }
                            MouseDrag::Terminal(_) | MouseDrag::DebugText(_) => {}
                        }
                        return Update::Redraw;
                    }
                    (KeyCode::Char('c'), MouseDrag::DebugText(selection))
                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        return selection.copy().unwrap_or(Update::Redraw);
                    }
                    (KeyCode::Char('c'), MouseDrag::Source { .. })
                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        e.copy_source_selection();
                        return Update::Redraw;
                    }
                    _ => {}
                }
            }
        }
        if let Event::Key(key) = event {
            if key.kind != KeyEventKind::Release
                && key.modifiers == (KeyModifiers::ALT | KeyModifiers::SHIFT)
                && matches!(key.code, KeyCode::Left | KeyCode::Right)
                && matches!(e.panel, Panel::Editing)
                && !shell_focused
                && panes.variables.is_empty()
            {
                if let Some(boundary) = panes.source.keyboard_divider() {
                    e.clear_hover();
                    let column = panes.source.divider_column(boundary);
                    let delta = if key.code == KeyCode::Left { -1 } else { 1 };
                    panes
                        .source
                        .move_divider(e, boundary, column.saturating_add_signed(delta));
                    return Update::Redraw;
                }
            }
        }
        let clear_hint = input && shell_focused && !e.message.is_empty();
        if clear_hint {
            e.message.clear();
        }
        let source_view = |e: &Editor| {
            (
                e.active_tab(),
                e.tabs().len(),
                e.file_panes,
                e.buffer.split_side(),
            )
        };
        let previous = source_view(e);
        let source_was_hidden = matches!(e.panel, Panel::Browser(_) | Panel::Help);
        let page = if let Some(run) = e.focused_execution() {
            panes.debug_text_area(run.pane, size.0).0.len()
        } else {
            panes.source.rows.len()
        };
        e.buffer
            .view
            .set_wrap_width(panes.source.active().wrap_width());
        let repaint = e.handle(event, page.max(1), crate::clipboard::read);
        if previous == source_view(e)
            && !e.quit
            && !source_was_hidden
            && e.diff.is_none()
            && !matches!(e.panel, Panel::Browser(_) | Panel::Help | Panel::Confirm(_))
            && input
            && (!shell_focused || !e.shell_focused())
        {
            e.buffer.view.viewport.cursor_when_scrolled = None;
        }
        match repaint {
            Repaint::All => Update::Redraw,
            _ if had_drag => Update::Redraw,
            Repaint::Shell => Update::Shell,
            Repaint::None if clear_hint => Update::Shell,
            Repaint::None => Update::None,
        }
    }

    fn mouse_button(
        &mut self,
        e: &mut Editor,
        mouse: MouseEvent,
        width: u16,
        panes: &PaneLayout,
    ) -> Update {
        if width == 0 || !matches!(e.panel, Panel::Editing) {
            return Update::None;
        }
        let terminal = &panes.bottom;
        let row = usize::from(mouse.row);
        let pointer = (mouse.row, mouse.column);
        let terminal_cell = (
            row.saturating_sub(terminal.start + 1)
                .min(terminal.len().saturating_sub(2)) as u16,
            mouse.column.min(width - 1),
        );
        // Some terminals reserve Shift+mouse for native selection. Ctrl and Alt
        // together extend the selection while each alone still follows a link.
        let extend = mouse.modifiers.contains(KeyModifiers::SHIFT)
            || mouse.modifiers == (KeyModifiers::CONTROL | KeyModifiers::ALT);
        // A terminal may forward only the release of a Shift+click. In that
        // case, adjust an existing selection only in its own active pane.
        let release_only = mouse.kind == MouseEventKind::Up(MouseButton::Left)
            && self.drag.is_none()
            && e.buffer.selection().is_some()
            && !e.shell_focused()
            && e.focused_execution().is_none();
        if extend
            && (mouse.kind == MouseEventKind::Down(MouseButton::Left) || release_only)
            && panes.source.rows.contains(&row)
        {
            if let Some(pane) = panes.source.hit(mouse.column) {
                if release_only
                    && (pane.tab != e.active_tab() || pane.side != panes.source.active().side)
                {
                    return Update::None;
                }
                e.select_tab(pane.tab);
                e.focus_pane(pane.side);
                e.buffer.end_inclusive_selection(true);
                let anchor = e.buffer.selection_anchor();
                let head = pane.drag_offset(&e.buffer, pointer, &panes.source.rows, anchor);
                e.buffer.view.viewport.cursor_when_scrolled = None;
                e.select_source(anchor, head);
                self.drag = (!release_only).then_some(MouseDrag::Source {
                    anchor,
                    last_cell: pointer,
                    click: None,
                });
                return Update::Redraw;
            }
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.drag = None;
                if row < panes.source.rows.start || row >= terminal.end || mouse.column >= width {
                    return Update::None;
                }
                if panes.source.rows.contains(&row) {
                    if !panes.variables.is_empty()
                        && usize::from(mouse.column) + 1 == panes.variables.start
                    {
                        self.drag = Some(MouseDrag::VariablesDivider {
                            start_column: mouse.column,
                            previous_width: e.preferred_variables_cols,
                        });
                        return Update::Redraw;
                    }
                    if panes.variables.contains(&usize::from(mouse.column)) {
                        if row == panes.source.rows.start
                            && self
                                .clicks
                                .is_double_click(mouse, ClickTarget::VariablesTitle)
                        {
                            e.variables_right = false;
                            e.select_bottom(BottomTab::Variables);
                            return Update::Redraw;
                        }
                        e.focus_shell(false);
                        e.focus_output(true);
                        if let Some(run) = e.current_execution_mut() {
                            run.show_variables();
                            let (body, columns) = panes.debug_text_area(run.pane, width);
                            self.drag = DebugSelection::begin(
                                run,
                                run.pane,
                                body,
                                columns,
                                mouse,
                                &mut self.clicks,
                            )
                            .map(MouseDrag::DebugText);
                        }
                        return Update::Redraw;
                    }
                    let Some(pane) = panes.source.hit(mouse.column) else {
                        return Update::None;
                    };
                    e.select_tab(pane.tab);
                    e.focus_pane(pane.side);
                    let (at, on_text) = pane.hit(&e.buffer, pointer, &panes.source.rows);
                    e.buffer.view.viewport.cursor_when_scrolled = None;
                    e.select_source(at, at);
                    let target = ClickTarget::Source {
                        tab: pane.tab,
                        offset: at,
                    };
                    let click = if !on_text {
                        None
                    } else if link_modifier(mouse.modifiers) {
                        Some(SourceClick::FollowDefinition)
                    } else if self.clicks.is_double_click(mouse, target) {
                        Some(SourceClick::SelectWord)
                    } else {
                        None
                    };
                    self.drag = Some(MouseDrag::Source {
                        anchor: at,
                        last_cell: pointer,
                        click,
                    });
                    return Update::Redraw;
                }
                let Some(bar) = &panes.bar else {
                    return Update::None;
                };
                if row == panes.bottom.start {
                    let tab = bar.at(usize::from(width), usize::from(mouse.column));
                    let dock_right = tab == Some(BottomTab::Variables)
                        && self
                            .clicks
                            .is_double_click(mouse, ClickTarget::VariablesTab);
                    self.drag = Some(MouseDrag::Divider {
                        tab: tab.unwrap_or(bar.active),
                        dock_right,
                        start_row: row,
                        previous_height: e.pane_preference(),
                        moved: false,
                    });
                    return Update::Redraw;
                }
                if bar.active != BottomTab::Terminal {
                    e.select_bottom(bar.active);
                    let Some(run) = e.current_execution_mut() else {
                        return Update::None;
                    };
                    let (body, columns) = panes.debug_text_area(run.pane, width);
                    let Some(selection) = DebugSelection::begin(
                        run,
                        run.pane,
                        body,
                        columns,
                        mouse,
                        &mut self.clicks,
                    ) else {
                        return Update::Redraw;
                    };
                    run.images.selected = None;
                    self.drag = Some(MouseDrag::DebugText(selection));
                    e.message.clear();
                    return Update::Redraw;
                }
                let Some(shell) = e.visible_shell() else {
                    return Update::None;
                };
                self.drag = Some(MouseDrag::Terminal(Box::new(TerminalSelection::new(
                    shell.screen(),
                    terminal_cell,
                ))));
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
                    MouseDrag::FileTab(tab) => {
                        let moved = tab.update(e, mouse, width, &panes.source, self.first_tab);
                        if !released {
                            self.drag = Some(drag);
                        }
                        return if moved { Update::Redraw } else { Update::None };
                    }
                    MouseDrag::Source {
                        anchor,
                        last_cell,
                        click,
                    } => {
                        if released && pointer == *last_cell {
                            match click {
                                Some(SourceClick::FollowDefinition) => e.follow_definition(*anchor),
                                Some(SourceClick::SelectWord) => {
                                    if let Some(word) = e.buffer.word_at(*anchor) {
                                        e.select_source(word.start, word.end);
                                        e.buffer.begin_inclusive_selection();
                                    }
                                }
                                None => {}
                            }
                            return Update::Redraw;
                        }
                        *click = None;
                        if pointer != *last_cell && !panes.source.rows.is_empty() {
                            let at = panes.source.active().drag_offset(
                                &e.buffer,
                                pointer,
                                &panes.source.rows,
                                *anchor,
                            );
                            e.select_source(*anchor, at);
                            *last_cell = pointer;
                        }
                    }
                    MouseDrag::SourceDivider {
                        count,
                        boundary,
                        start_column,
                        previous_ratio,
                    } => {
                        if *count != panes.source.count() {
                            return Update::Redraw;
                        }
                        if mouse.column == *start_column {
                            e.set_divider_ratio(*count, *boundary, *previous_ratio);
                        } else {
                            panes
                                .source
                                .move_divider(e, *boundary, usize::from(mouse.column));
                        }
                    }
                    MouseDrag::VariablesDivider {
                        start_column,
                        previous_width,
                    } => {
                        if panes.variables.is_empty() {
                            return Update::Redraw;
                        }
                        if mouse.column == *start_column {
                            e.preferred_variables_cols = *previous_width;
                        } else {
                            let columns = width.saturating_sub(mouse.column.saturating_add(1));
                            e.set_variables_width(usize::from(width), usize::from(columns));
                        }
                    }
                    MouseDrag::Divider {
                        tab,
                        dock_right,
                        start_row,
                        previous_height,
                        moved,
                    } => {
                        if released && row == *start_row {
                            e.set_pane_preference(*previous_height);
                            if !*moved && mouse.column < width {
                                if *dock_right {
                                    e.variables_right = true;
                                }
                                e.select_bottom(*tab);
                            }
                        } else {
                            *moved |= row != *start_row;
                            e.set_pane_height(panes.bottom.end.saturating_sub(row));
                        }
                    }
                    MouseDrag::Terminal(selection) => {
                        if !released {
                            selection.head = Some(terminal_cell);
                        } else if selection.head.is_none()
                            && selection.point(terminal_cell) == selection.anchor
                            && terminal.contains(&row)
                            && row > terminal.start
                            && mouse.column < width
                        {
                            e.focus_shell(true);
                        } else if let Some(text) = selection.text(terminal_cell) {
                            return Update::Copy {
                                text,
                                pane: "Terminal",
                                image: None,
                            };
                        }
                    }
                    MouseDrag::DebugText(selection) => {
                        if released {
                            return selection.release(pointer, e);
                        }
                        selection.extend(pointer);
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
        let eval_scroll = matches!(e.panel, Panel::Prompt(PromptKind::Evaluate(_), _))
            && (panes.bottom.contains(&y)
                || (panes.source.rows.contains(&y)
                    && panes.variables.contains(&usize::from(mouse.column))));
        if mouse.column >= width
            || y < panes.source.rows.start
            || y >= panes.bottom.end
            || !(matches!(e.panel, Panel::Editing) || eval_scroll)
        {
            return false;
        }
        let source = &panes.source.rows;
        if source.contains(&y) {
            if panes.variables.contains(&usize::from(mouse.column)) {
                if self.drag.is_some() || y == source.start {
                    return false;
                }
                if let Some(run) = e.current_execution_mut() {
                    run.scroll_rows(DebugPane::Variables, delta, source.len().saturating_sub(1));
                }
                return true;
            }
            let Some(pane) = panes.source.hit(mouse.column) else {
                return false;
            };
            let buffer = e.tab_buffer_mut(pane.tab);
            if !pane.scroll(buffer, delta, source.len()) {
                return false;
            }
            let view = e.tab_buffer_mut(pane.tab).view_on_mut(pane.side);
            view.viewport.cursor_when_scrolled = Some(view.cursor());
        } else if y == panes.bottom.start {
            return false; // pane header
        } else if panes.tab() == Some(BottomTab::Terminal) {
            if e.shell_focused() {
                e.message.clear();
            }
            let Some(shell) = &mut e.shell else {
                return false;
            };
            shell.wheel(
                delta,
                mouse.column,
                (y - panes.bottom.start - 1) as u16,
                mouse.modifiers,
            );
        } else if let Some(run) = e.current_execution_mut() {
            if panes.tab() == Some(BottomTab::Variables) {
                run.scroll_rows(
                    DebugPane::Variables,
                    delta,
                    panes.bottom.len().saturating_sub(1),
                );
                return true;
            }
            if y < panes.output.start {
                return run.scroll_progress(delta.signum(), panes.bottom.len());
            }
            run.scroll_rows(DebugPane::Output, delta, panes.output.len());
        }
        true
    }

    pub fn draw_shell_update(
        &mut self,
        out: &mut impl Write,
        e: &mut Editor,
        size: (u16, u16),
        colors: bool,
    ) -> io::Result<()> {
        // Closing the shell changes the layout. A selection or divider drag has its own overlay.
        if e.visible_shell().is_none() || self.drag.is_some() {
            return self.draw(out, e, size, colors);
        }
        let width = usize::from(size.0);
        let end = e.body_rows(size.1).end;
        let height = e.pane_height(size.1);
        if width == 0 || height == 0 {
            return Ok(());
        }
        let rows = end - height..end;
        let focused = e.shell_focused();
        let message = e.message.clone();
        if focused {
            queue!(out, Hide)?;
        } else {
            queue!(out, SavePosition)?;
        }
        let offset = e
            .visible_shell()
            .expect("visible shell")
            .screen()
            .display_offset();
        if offset != self.shell_offset {
            if let Some(bar) = BottomBar::new(e, width) {
                bar.draw(out, e, &rows, width)?;
            }
            self.shell_offset = offset;
        }
        let shell = e.shell.as_mut().expect("visible shell");
        for row in shell.damaged_rows() {
            let y = rows.start + 1 + row;
            if y < rows.end {
                draw_shell_row(out, shell.screen(), row, y, width, colors, None)?;
            }
        }
        if focused {
            if message != self.shell_hint {
                clear_row(out, usize::from(size.1) - 1)?;
                text(out, shell_hint(&message), 0, width)?;
                self.shell_hint = message;
            }
            queue!(out, SetAttribute(Attribute::Reset))?;
            if let Some((x, y)) = shell_caret(shell, &rows, width) {
                queue!(
                    out,
                    MoveTo(x as u16, y as u16),
                    SetCursorStyle::SteadyBlock,
                    Show
                )?;
            }
        } else {
            queue!(out, SetAttribute(Attribute::Reset), RestorePosition)?;
        }
        out.flush()?;
        shell.reset_damage();
        Ok(())
    }

    pub fn draw(
        &mut self,
        out: &mut impl Write,
        e: &mut Editor,
        size: (u16, u16),
        colors: bool,
    ) -> io::Result<()> {
        self.draw_frame(out, e, size, colors, false)
    }

    pub fn draw_frame(
        &mut self,
        out: &mut impl Write,
        e: &mut Editor,
        size: (u16, u16),
        colors: bool,
        incremental: bool,
    ) -> io::Result<()> {
        let previous = self.cursor_frame.take();
        let (width, height) = (usize::from(size.0), usize::from(size.1));
        if width == 0 || height == 0 {
            return Ok(());
        }
        if let Some(comparison) = &e.diff {
            return diff::draw(out, e, comparison, width, height, colors);
        }
        if let Some(run) = e.current_execution_mut() {
            // A background pause must not replace the log during a drag.
            if matches!(&self.drag, Some(MouseDrag::DebugText(s)) if s.pane() == DebugPane::Output)
            {
                run.pane = DebugPane::Output;
            }
            run.resize_output(width);
        }
        let total_body = height.saturating_sub(2);
        let panes = PaneLayout::new(e, size);
        let body = panes.source.rows.len();
        let col = e.buffer.column();
        if !matches!(e.panel, Panel::Browser(_) | Panel::Help) {
            panes.source.follow(&mut e.buffer, col);
        }
        let active = panes.source.active();
        let run = e.visible_execution();
        let focused_run = e.focused_execution();
        let live_shell = e.visible_shell();
        let stale_drag = match &self.drag {
            Some(MouseDrag::FileTab(tab)) => {
                tab.current != e.active_tab() || panes.source.rows.start == 0
            }
            Some(MouseDrag::SourceDivider { count, .. }) => *count != panes.source.count(),
            Some(MouseDrag::VariablesDivider { .. }) => panes.variables.is_empty(),
            Some(MouseDrag::DebugText(selection)) => {
                let (body, columns) = panes.debug_text_area(selection.pane(), size.0);
                run.is_none()
                    || !selection.fits(body, columns)
                    || (selection.pane() == DebugPane::Variables
                        && run.is_some_and(|r| !r.can_evaluate()))
            }
            Some(MouseDrag::Terminal(selection)) => live_shell.is_none_or(|s| {
                selection.screen.columns() != s.screen().columns()
                    || selection.screen.screen_lines() != s.screen().screen_lines()
            }),
            Some(MouseDrag::Divider { .. }) => panes.bottom.is_empty(),
            _ => false,
        };
        if stale_drag {
            self.edge_scroll = None;
            self.drag = None;
        }
        let selection = match &self.drag {
            Some(MouseDrag::Terminal(s)) => Some(s.as_ref()),
            _ => None,
        };
        let debug_selection = match &self.drag {
            Some(MouseDrag::DebugText(s)) => Some(s),
            _ => None,
        };
        let screen = selection
            .map(|s| &s.screen)
            .or_else(|| live_shell.map(|s| s.screen()));
        let shell_focused = e.shell_focused();
        let b = &e.buffer;
        let row = b.row();
        let source_cursor = active.position(b, b.cursor(), col, &panes.source.rows);
        let editing = matches!(e.panel, Panel::Editing) && !shell_focused;
        let matching = if source_cursor.is_some()
            && editing
            && !self.terminal_selection
            && focused_run.is_none()
            && b.selection().is_none()
        {
            matching_bracket(b, e.syntax.as_ref())
        } else {
            None
        };
        let mut source_only = false;
        if source_cursor.is_some() && editing && self.drag.is_none() && !self.terminal_selection {
            self.cursor_frame = navigation::CursorFrame::capture(e, &panes, matching, colors, col);
            if let (Some(old), Some(new)) =
                (previous.filter(|_| incremental), &mut self.cursor_frame)
            {
                if new.paint(old, out, e, &panes.source, size)? {
                    return Ok(());
                }
                // Editing can dirty the tab, status and diagnostic, but incoming
                // execution or shell updates always request a separate full frame.
                source_only = true;
            }
        }
        let mut props_caret = None;
        queue!(out, Hide)?;
        if panes.source.rows.start > 0 {
            if e.file_panes {
                panes.source.draw_file_tabs(out, e)?;
            } else {
                let tabs = TabBar::new(e, width, self.first_tab);
                self.first_tab = tabs.first;
                tabs.draw(out, e)?;
            }
        }
        for (row, y) in panes.source.rows.clone().enumerate() {
            if let Some(frame) = &mut self.cursor_frame {
                frame.draw_row(out, e, &panes.source, y, false)?;
                continue;
            }
            clear_row(out, y)?;
            if let Panel::Browser(browser) = &e.panel {
                browser_row(out, browser, row, body - 1, width)?;
                continue;
            }
            if matches!(e.panel, Panel::Help) {
                if let Some(line) = HELP.get(row) {
                    text(out, line, 0, width)?;
                }
                continue;
            }
            if let Panel::Arguments(prompt) = &e.panel {
                let entries = &e.argument_history.entries;
                if let Some(row) = prompt.row_at(entries.len(), body, row) {
                    match row {
                        ArgumentRow::History(i) => {
                            let marker = if prompt.selected == Some(i) {
                                "> "
                            } else {
                                "  "
                            };
                            let label = prompt.history_label(&entries[i]);
                            text(out, &format!("{marker}{label}"), 0, width)?;
                        }
                        ArgumentRow::Option(ArgumentField::Props)
                            if prompt.field == ArgumentField::Props =>
                        {
                            let x = input_line(out, "> -p JSON: ", &prompt.values.props, width)?;
                            props_caret = Some((x, y));
                        }
                        ArgumentRow::Option(field) => {
                            let marker = if prompt.field == field { "> " } else { "  " };
                            text(
                                out,
                                &format!("{marker}{}", prompt.option_label(field)),
                                0,
                                width,
                            )?;
                        }
                    }
                    continue;
                }
            }
            panes.source.draw_row(out, e, y, colors, matching)?;
        }
        if let Some(bar) = panes.bar.as_ref().filter(|_| !source_only) {
            bar.draw(out, e, &panes.bottom, width)?;
        }
        if let Some(run) = run.filter(|_| !source_only) {
            if !panes.variables.is_empty() || panes.tab() == Some(BottomTab::Variables) {
                draw_variables(
                    out,
                    run,
                    &panes,
                    shell_focused,
                    size.0,
                    debug_selection.filter(|s| s.pane() == DebugPane::Variables),
                )?;
            }
            if panes.tab() == Some(BottomTab::Output) {
                draw_output(
                    out,
                    run,
                    debug_selection.filter(|s| s.pane() == DebugPane::Output),
                    &panes,
                    width,
                    colors,
                )?;
            }
        }
        if let Some(screen) = screen.filter(|_| !source_only) {
            let selected = selection.and_then(|s| s.head.map(|head| s.range(head)));
            self.shell_offset = screen.display_offset();
            draw_shell(out, screen, selected, &panes.bottom, width, colors)?;
        }
        let prompt_hint = match &e.panel {
            Panel::Prompt(PromptKind::Evaluate(_), _) => Some(if run.is_some_and(|r| r.evaluating) {
                "Evaluating...   Esc Back to debugger   F12 Stop"
            } else {
                if run.is_some_and(|r| !r.active()) {
                    "Enter Evaluate   Up/Down History   Esc Back to Output   F12 Close"
                } else {
                    "Enter Evaluate   Up/Down History   Esc Back to debugger   F12 Stop"
                }
            }),
            Panel::Browser(browser) => Some(browser.listing_error.as_deref().unwrap_or(match browser.purpose {
                BrowserPurpose::Open | BrowserPurpose::Split => "Up/Down Select   Tab Mark   Enter/Click Open   Left Parent   Type path   Esc Cancel",
                BrowserPurpose::Compare => "Up/Down Select   Enter/Click Compare   Left Parent   Type path   Esc Cancel",
            })),
            Panel::Arguments(_) => Some(if e.current_execution().is_some_and(Execution::active) {
                "Enter Restart current session   Tab Fields   Space Toggle   Up/Down History   Esc Cancel"
            } else {
                "Enter Start   Tab Fields   Space Toggle   Up/Down History   Esc Cancel"
            }),
            _ => None,
        };
        if let Some(hint) = prompt_hint {
            if height >= 2 {
                clear_row(out, total_body)?;
                queue!(out, SetAttribute(Attribute::Reverse))?;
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
            }
        } else if height >= 2 {
            draw_status(out, e, size, col)?;
        }
        clear_row(out, height - 1)?;
        let mut caret = None;
        match (live_shell.filter(|_| shell_focused), &e.panel, focused_run) {
            _ if self.terminal_selection => {
                text(
                    out,
                    "Esc Resume editing   Drag to select, then right-click Copy",
                    0,
                    width,
                )?;
            }
            _ if debug_selection.is_some() || selection.is_some() => {
                let hint =
                    debug_selection.map_or("Release to copy   Esc Cancel", DebugSelection::hint);
                text(out, hint, 0, width)?;
            }
            (Some(shell), _, _) => {
                text(out, shell_hint(&e.message), 0, width)?;
                self.shell_hint.clone_from(&e.message);
                caret = shell_caret(shell, &panes.bottom, width);
            }
            (None, _, Some(run)) => {
                let used = if run.images.selected.is_some() {
                    text(out, "Enter Open image   m New window   ", 0, width)?
                } else {
                    0
                };
                let hint = match run.state {
                    _ if run.evaluating => "Evaluating...   F12/x Stop",
                    State::Finished if run.can_evaluate() => "e Evaluate  Tab Vars  Esc Edit  F12 Close Output  F7 Run  F8 Debug",
                    State::Paused(_) => {
                        "s Into  n Over  o Out  c Continue  e Evaluate  b Break  Tab Output/Vars  x Stop"
                    }
                    State::Running | State::Stopping if run.kind == Kind::Run => {
                        "Esc Back to editor   F12/x Stop   Wheel/PgUp/PgDn Scroll"
                    }
                    State::Running | State::Stopping => {
                        "F12/x Stop   F9 Breakpoint   Wheel/PgUp/PgDn Scroll"
                    }
                    _ => "Esc Edit   F12 Close Output   F7 Run   F8 Debug   Wheel/PgUp/PgDn Scroll",
                };
                text(
                    out,
                    if e.message.is_empty() {
                        hint
                    } else {
                        &e.message
                    },
                    0,
                    width - used,
                )?;
                caret = source_cursor;
            }
            (None, Panel::FileMenu(prompt), None) => {
                let menu = file_menu::Menu::new(*prompt, width, &panes.source.rows);
                menu.draw(out, width)?;
            }
            (None, Panel::Help, None) => {
                let mut footer = String::from("Press any key to return");
                if let Some(status) = e.services.propertee_status() {
                    footer.push_str("   ");
                    footer.push_str(&status);
                }
                text(out, &footer, 0, width)?;
            }
            (None, Panel::Confirm(_), None) => {
                text(
                    out,
                    "Unsaved changes. [S]ave  [D]iscard  [Esc] Cancel",
                    0,
                    width,
                )?;
            }
            (None, Panel::Prompt(kind, input), None) => {
                caret = Some((input_line(out, kind.label(), input, width)?, height - 1));
            }
            (None, Panel::Arguments(prompt), None) => {
                let label = match prompt.kind {
                    Kind::Run => "Run args: ",
                    Kind::Debug => "Debug args: ",
                };
                if body == 0 && prompt.field == ArgumentField::Props {
                    caret = Some((
                        input_line(out, "-p JSON: ", &prompt.values.props, width)?,
                        height - 1,
                    ));
                } else if body == 0 && prompt.field != ArgumentField::Args {
                    text(out, &prompt.option_label(prompt.field), 0, width)?;
                } else {
                    let x = input_line(out, label, &prompt.values.args, width)?;
                    caret = if prompt.field == ArgumentField::Args {
                        Some((x, height - 1))
                    } else {
                        props_caret
                    };
                }
            }
            (None, Panel::Browser(browser), None) => {
                let label = match browser.purpose {
                    BrowserPurpose::Open => "Open: ",
                    BrowserPurpose::Split => "Split: ",
                    BrowserPurpose::Compare => "Compare: ",
                };
                caret = Some((input_line(out, label, &browser.input, width)?, height - 1));
            }
            (None, Panel::Editing, None) => {
                if let Some(c) = &e.completion {
                    let hint = format!(
                        "{}/{}  {}   Tab/Arrows choose   Enter accept   Esc cancel",
                        c.selected + 1,
                        c.choices.len(),
                        c.choices[c.selected]
                    );
                    text(out, &hint, 0, width)?;
                    if let Some(cursor) = source_cursor {
                        completion_menu(out, c, cursor, active, &panes.source.rows)?;
                    }
                } else {
                    let hint = if !e.message.is_empty() {
                        &e.message
                    } else if let Some(diagnostic) = &e.services.diagnostic {
                        diagnostic
                    } else if e.file_panes {
                        "Alt+? or F1 Help   Ctrl+L Next pane   Ctrl+P Return to tabs   Ctrl+S Save"
                    } else if b.split_side().is_some() {
                        "Alt+? or F1 Help   Ctrl+L Switch pane   Ctrl+\\ Close split   Ctrl+S Save"
                    } else if e.language().is_script() {
                        "Alt+? or F1 Help ^T Shell ^S Save ^K Check F7 Run F8 Debug F9 Brk ^Q Quit"
                    } else if e.propertee().is_some() {
                        "Alt+? or F1 Help ^T Shell ^S Save F4 Fmt ^K Check F7 Run F8 Debug F9 Brk ^Q Quit"
                    } else {
                        "Alt+? or F1 Help ^T Shell ^S Save ^O Open ^F Find ^Q Quit"
                    };
                    text(out, hint, 0, width)?;
                    if let Some((at, message)) = e.hover() {
                        if let Some(anchor) =
                            active.position(b, at, b.column_at(at), &panes.source.rows)
                        {
                            hover_popup(
                                out,
                                message,
                                anchor,
                                active,
                                &panes.source.rows,
                                (width, height),
                                colors,
                            )?;
                        }
                    } else if let (Some(signature), Some((x, y))) = (
                        e.signature
                            .as_ref()
                            .filter(|_| e.message.is_empty() && b.selection().is_none()),
                        source_cursor,
                    ) {
                        let column = b.column_at(signature.start.max(b.start(row)));
                        let anchor = (x.saturating_sub(col.saturating_sub(column) + 1), y);
                        signature_hint(
                            out,
                            signature,
                            anchor,
                            active,
                            &panes.source.rows,
                            (width, height),
                            colors,
                        )?;
                    }
                }
                caret = source_cursor;
            }
        }
        queue!(out, SetAttribute(Attribute::Reset))?;
        if let Some((x, y)) = caret {
            // A bar keeps the last highlighted letter legible in vi normal mode.
            let word_selected = e.mode != Mode::ViVisual && b.has_inclusive_selection();
            let shape = if shell_focused || (editing && e.mode.vi_command() && !word_selected) {
                SetCursorStyle::SteadyBlock
            } else {
                SetCursorStyle::SteadyBar
            };
            queue!(out, MoveTo(x as u16, y as u16), shape)?;
            // A block cursor can mask a match or look like an extra selected cell.
            let hide_caret = editing
                && ((!b.has_inclusive_selection() && b.selection().is_some())
                    || e.found
                        .as_ref()
                        .is_some_and(|hit| hit.contains(&b.cursor())));
            if !hide_caret {
                queue!(out, Show)?;
            }
        }
        out.flush()?;
        if let Some(shell) = &mut e.shell {
            shell.reset_damage();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::Term;
    use vte::ansi::Processor;

    #[test]
    fn hover_wraps_words_and_wide_graphemes_without_splitting_clusters() {
        let lines = hover_lines("one two\n한e\u{301}글\nnext", 4, 4);
        assert_eq!(lines, ["one", "two", "한e\u{301}", "글"]);
    }

    #[test]
    fn mouse_hover_wakes_once_only_for_source_names_and_preserves_the_caret() {
        let file = crate::file::ScriptFile {
            path: Some("hover.tee".into()),
            original: Some("\"한\"\nPROGRESS(2)".into()),
            ..Default::default()
        };
        let mut e = Editor::new(file, Mode::Standard);
        let mut view = View::default();
        let size = (40, 10);
        let moved = |column, row| {
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        for (x, y) in [(4, 0), (0, 1), (11, 1), (22, 1), (4, 8)] {
            view.handle(&mut e, moved(x, y), size);
            assert!(view.poll_interval(None).is_none());
        }
        let now = Instant::now();
        view.handle(&mut e, moved(4, 1), size);
        assert!(view.poll_interval(None).is_some());
        assert!(!view.tick_hover(&mut e, now));
        assert!(view.tick_hover(&mut e, now + Duration::from_secs(1)));
        assert_eq!(e.buffer.cursor(), 0);
        assert!(view.poll_interval(None).is_none());
        let mut frame = Vec::new();
        view.draw(&mut frame, &mut e, size, false).unwrap();
        assert!(String::from_utf8(frame)
            .unwrap()
            .contains("PROGRESS(value)"));
        view.handle(&mut e, moved(5, 1), size);
        assert!(e.hover().is_some());
        assert!(matches!(
            view.handle(&mut e, moved(0, 1), size),
            Update::Redraw
        ));
        assert!(e.hover().is_none());
        assert!(view.poll_interval(None).is_none());
        view.handle(&mut e, moved(4, 1), size);
        view.handle(&mut e, Event::Key(KeyCode::Right.into()), size);
        assert!(view.poll_interval(None).is_none());
        assert!(!view.tick_hover(&mut e, now + Duration::from_secs(2)));

        e.buffer.open_split();
        view.handle(&mut e, moved(4, 1), size);
        assert!(view.poll_interval(None).is_none(), "inactive left pane");
        view.handle(&mut e, moved(24, 1), size);
        assert!(view.poll_interval(None).is_some(), "active right pane");
        view.handle(&mut e, Event::FocusLost, size);
        assert!(view.poll_interval(None).is_none());
    }

    #[test]
    fn terminal_selection_snaps_to_wide_glyphs_and_joins_only_soft_wraps() {
        let mut term = Term::new(Default::default(), &TermSize::new(5, 5), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(
            &mut term,
            "A한e\u{301}Bcd\r\n\r\n\x1b[31m끝!\x1b[m".as_bytes(),
        );
        // The first line wraps after B. The next logical line is empty.
        let mut selection = TerminalSelection {
            screen: term.grid().clone(),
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

    #[test]
    fn resizing_a_fullscreen_child_rewraps_the_shell_history_behind_it() {
        use alacritty_terminal::grid::Scroll;

        let mut term = Term::new(Default::default(), &TermSize::new(8, 4), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, "1234567한AB\r\nx\r\ny\r\nz\r\nw".as_bytes());
        parser.advance(&mut term, b"\x1b[?1049h\x1b[H01234567\x1b[2;1HAPP");
        term.resize(TermSize::new(4, 4));
        let row_text = |y| {
            shell_row(term.grid(), y)[..]
                .iter()
                .map(|c| c.c)
                .collect::<String>()
        };
        assert_eq!(row_text(0), "0123");
        assert_eq!(row_text(1), "APP ");

        parser.advance(&mut term, b"\x1b[?1049l");
        term.scroll_display(Scroll::Top);
        let selection = TerminalSelection::new(term.grid(), (0, 0));
        assert_eq!(selection.text((3, 0)).as_deref(), Some("1234567한AB\nx"));
    }
}
