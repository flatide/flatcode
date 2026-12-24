//! Repeated editor input can arrive faster than a remote terminal can paint.
//! Keep all edits and movements, and reuse unchanged terminal rows.
use super::{clear_row, draw_status, PaneLayout, SourceLayout, View};
use crate::editor::{Editor, Mode, Panel};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::queue;
use crossterm::style::{Attribute, SetAttribute};
use std::io::{self, Write};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepeatKey {
    Move,
    Type,
    Delete,
}

impl RepeatKey {
    pub fn typing(self) -> bool {
        self == Self::Type
    }
}

impl View {
    pub fn repeat_key(&self, e: &Editor, event: &Event) -> Option<RepeatKey> {
        let Event::Key(key) = event else { return None };
        if key.kind == KeyEventKind::Release
            || self.terminal_selection
            || self.drag.is_some()
            || e.diff.is_some()
            || !matches!(e.panel, Panel::Editing)
            || e.shell_focused()
            || e.focused_execution().is_some()
            || e.completion.is_some()
            || e.mode == Mode::ViVisual
            || (e.mode == Mode::ViNormal && !e.message.is_empty())
        {
            return None;
        }
        if !e.mode.vi_command()
            && key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
            && matches!(key.code, KeyCode::Char(c) if !c.is_control())
        {
            return Some(RepeatKey::Type);
        }
        if !key.modifiers.is_empty() {
            return None;
        }
        match key.code {
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown => Some(RepeatKey::Move),
            KeyCode::Char('h' | 'j' | 'k' | 'l') if e.mode == Mode::ViNormal => {
                Some(RepeatKey::Move)
            }
            KeyCode::Backspace | KeyCode::Delete if !e.mode.vi_command() => Some(RepeatKey::Delete),
            _ => None,
        }
    }

    // A short line between two long ones can change the horizontal scroll
    // position even if the intermediate frame never reaches the terminal.
    pub fn follow_source(&self, e: &mut Editor, size: (u16, u16)) {
        let panes = PaneLayout::new(e, size);
        let col = e.buffer.column();
        panes.source.follow(&mut e.buffer, col);
    }
}

pub(super) struct CursorFrame {
    tab: usize,
    revision: u64,
    mode: Mode,
    cursor: usize,
    col: usize,
    colors: bool,
    matching: Option<usize>,
    top: usize,
    left: usize,
    gutter: Option<usize>,
    bracket: Option<usize>,
    // Store the rendered bytes, including styles. One keystroke can change
    // highlighting on other lines or the same document in a second pane.
    rows: Vec<Vec<u8>>,
    scratch: Vec<u8>,
}

impl CursorFrame {
    pub(super) fn capture(
        e: &Editor,
        panes: &PaneLayout,
        matching: Option<usize>,
        colors: bool,
        col: usize,
    ) -> Option<Self> {
        let b = &e.buffer;
        if !matches!(e.panel, Panel::Editing)
            || e.focused_execution().is_some()
            || e.shell_focused()
            || !panes.variables.is_empty()
            || b.selection().is_some()
            || e.found.is_some()
            || e.completion.is_some()
            || e.signature.is_some()
            || e.hover().is_some()
            || !e.message.is_empty()
        {
            return None;
        }
        let pane = panes.source.active();
        Some(Self {
            tab: e.active_tab(),
            revision: b.revision,
            mode: e.mode,
            cursor: b.cursor(),
            col,
            colors,
            matching,
            top: pane.top(b),
            left: b.view.viewport.left,
            gutter: (colors && e.syntax.is_some() && e.show_line_numbers)
                .then(|| pane.screen_line(b, b.start(b.row()))),
            bracket: matching.map(|at| pane.screen_line(b, at)),
            rows: Vec::new(),
            scratch: Vec::new(),
        })
    }

    pub(super) fn draw_row(
        &mut self,
        out: &mut impl Write,
        e: &Editor,
        layout: &SourceLayout,
        y: usize,
        force: bool,
    ) -> io::Result<()> {
        if cfg!(windows) {
            // Legacy Windows consoles may execute queued commands immediately.
            clear_row(out, y)?;
            return layout.draw_row(out, e, y, self.colors, self.matching);
        }
        let row = y - layout.rows.start;
        let start = row * layout.count();
        let full = force || start >= self.rows.len();
        if full {
            clear_row(out, y)?;
            if start >= self.rows.len() {
                self.rows.resize_with(start + layout.count(), Vec::new);
            }
        }
        for (i, pane) in layout.panes.iter().enumerate() {
            let previous = &mut self.rows[start + i];
            self.scratch.clear();
            pane.draw_row(&mut self.scratch, e, row, self.colors, self.matching)?;
            if full {
                pane.start_column(out, y)?;
            } else if *previous == self.scratch {
                continue;
            } else if layout.count() == 1 {
                clear_row(out, y)?;
            } else {
                // ECH erases only this pane, preserving dividers and adjacent text.
                queue!(
                    out,
                    MoveTo(pane.x as u16, y as u16),
                    SetAttribute(Attribute::Reset)
                )?;
                write!(out, "\x1b[{}X", pane.width)?;
            }
            out.write_all(&self.scratch)?;
            std::mem::swap(previous, &mut self.scratch);
        }
        Ok(())
    }

    // A cursor move can skip most rendering. For edits or viewport changes,
    // keep the cached pane contents for byte comparisons in draw_row.
    pub(super) fn paint(
        &mut self,
        previous: Self,
        out: &mut impl Write,
        e: &Editor,
        layout: &SourceLayout,
        size: (u16, u16),
    ) -> io::Result<bool> {
        let rows = &layout.rows;
        if !cfg!(windows) && previous.rows.len() != rows.len() * layout.count() {
            return Ok(false);
        }
        self.rows = previous.rows;
        self.scratch = previous.scratch;
        let shift = self.top.abs_diff(previous.top);
        if self.tab != previous.tab
            || self.revision != previous.revision
            || self.mode != previous.mode
            || self.left != previous.left
            || shift >= rows.len()
            || (shift > 0 && (cfg!(windows) || layout.count() > 1))
            || (e.buffer.split_side().is_some() && self.matching != previous.matching)
        {
            return Ok(false);
        }
        if self.cursor == previous.cursor && shift == 0 {
            return Ok(true);
        }
        queue!(out, Hide)?;
        if shift > 0 {
            // Restrict VT scrolling to the source. Leave tabs, Output, shell
            // and status in place and restore the full scrolling region.
            let direction = if self.top > previous.top { 'S' } else { 'T' };
            if self.top > previous.top {
                self.rows.rotate_left(shift);
            } else {
                self.rows.rotate_right(shift);
            }
            write!(
                out,
                "\x1b[{};{}r\x1b[{shift}{direction}\x1b[r",
                rows.start + 1,
                rows.end
            )?;
        }
        for y in rows.clone() {
            let line = self.top + y - rows.start;
            let old_line = (previous.top..previous.top + rows.len()).contains(&line);
            let gutter_changed = self.gutter != previous.gutter
                && (self.gutter == Some(line) || previous.gutter == Some(line));
            if !old_line
                || gutter_changed
                || self.bracket == Some(line)
                || previous.bracket == Some(line)
            {
                self.draw_row(out, e, layout, y, !old_line)?;
            }
        }
        draw_status(out, e, size, self.col)?;
        queue!(out, SetAttribute(Attribute::Reset))?;
        if let Some((x, y)) = layout
            .active()
            .position(&e.buffer, self.cursor, self.col, rows)
        {
            queue!(out, MoveTo(x as u16, y as u16), Show)?;
        }
        out.flush()?;
        Ok(true)
    }
}
