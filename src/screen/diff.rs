use super::{clear_row, text};
use crate::buffer::display_width;
use crate::diff::{Diff, DiffLine};
use crate::editor::{Document, Editor};
use crossterm::cursor::{Hide, MoveTo};
use crossterm::queue;
use crossterm::style::{Attribute, Color, SetAttribute, SetForegroundColor};
use std::io::{self, Write};

fn heading(
    out: &mut impl Write,
    label: &str,
    doc: &Document,
    tab: usize,
    width: usize,
) -> io::Result<()> {
    let dirty = if doc.dirty() { "*" } else { "" };
    let used = text(out, &format!("{label} {}{dirty}  ", tab + 1), 0, width)?;
    let path = doc
        .file
        .path
        .as_ref()
        .map_or_else(|| "[untitled]".into(), |p| p.to_string_lossy());
    let room = width - used;
    text(out, &path, display_width(&path).saturating_sub(room), room)?;
    Ok(())
}

fn source(
    out: &mut impl Write,
    line: &DiffLine,
    marker: char,
    gutter: usize,
    width: usize,
    column: usize,
) -> io::Result<()> {
    if gutter > 1 {
        write!(
            out,
            "{:>digits$} {marker} ",
            line.number,
            digits = gutter - 3
        )?;
    } else if gutter == 1 {
        write!(out, "{marker}")?;
    }
    let content = width - gutter;
    let used = text(out, line.text, column, content)?;
    if !line.note.is_empty() && used < content {
        let skip = if used == 0 {
            column.saturating_sub(display_width(line.text))
        } else {
            0
        };
        text(out, line.note, skip, content - used)?;
    }
    Ok(())
}

fn footer(diff: &Diff, tabs: usize) -> String {
    let count = diff.changes.len();
    let index = diff
        .changes
        .partition_point(|change| change.end <= diff.cursor);
    let summary = if count == 0 {
        "No differences".to_owned()
    } else if diff
        .changes
        .get(index)
        .is_some_and(|change| change.contains(&diff.cursor))
    {
        format!("Change {}/{count}", index + 1)
    } else {
        format!("{count} change{}", if count == 1 { "" } else { "s" })
    };
    let switch = if tabs > 2 {
        "   Tab/Shift+Tab File"
    } else {
        ""
    };
    format!("Diff   {summary}   Esc Edit   n/N Next/Prev{switch}   ↑↓/Wheel Scroll   ←→ Pan")
}

pub(super) fn draw(
    out: &mut impl Write,
    editor: &Editor,
    diff: &Diff,
    width: usize,
    height: usize,
    colors: bool,
) -> io::Result<()> {
    let right = &editor.tabs()[diff.right_tab];
    let split = (width - 1) / 2;
    let right_width = width - split - 1;
    let gutter = diff.gutter(split, editor.show_line_numbers);
    queue!(out, Hide)?;
    clear_row(out, 0)?;
    queue!(out, SetAttribute(Attribute::Bold))?;
    heading(out, "Left", editor, editor.active_tab(), split)?;
    queue!(out, MoveTo(split as u16, 0))?;
    write!(out, "│")?;
    if right_width > 0 {
        heading(out, "Right", right, diff.right_tab, right_width)?;
    }
    for y in 1..height.saturating_sub(1) {
        clear_row(out, y)?;
        let row_index = diff.top + y - 1;
        let row = diff.rows.get(row_index);
        let focused = row.is_some() && row_index == diff.cursor;
        queue!(out, MoveTo(split as u16, y as u16))?;
        write!(out, "{}", if focused { '┃' } else { '│' })?;
        let Some(row) = row else { continue };
        let panes = [
            (0, split, '-', Color::Red),
            (split + 1, right_width, '+', Color::Green),
        ];
        for ((x, room, sign, color), line) in panes
            .into_iter()
            .zip(row.lines(&editor.buffer, &right.buffer))
        {
            let Some(line) = line else { continue };
            if room == 0 {
                continue;
            }
            queue!(out, MoveTo(x as u16, y as u16))?;
            if row.changed && colors {
                queue!(out, SetForegroundColor(color))?;
            }
            source(
                out,
                &line,
                if row.changed { sign } else { ' ' },
                gutter,
                room,
                diff.column,
            )?;
            queue!(out, SetAttribute(Attribute::Reset))?;
        }
    }
    if height > 1 {
        clear_row(out, height - 1)?;
        queue!(out, SetAttribute(Attribute::Reverse))?;
        text(out, &footer(diff, editor.tabs().len()), 0, width)?;
    }
    queue!(out, SetAttribute(Attribute::Reset))?;
    out.flush()
}
