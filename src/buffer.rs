use std::collections::{BTreeSet, VecDeque};
use std::ops::{Range, RangeInclusive};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

mod vi;
mod views;
mod wrap;
pub use views::{BufferView, Side};
pub use wrap::WrappedLines;

pub const TAB_STOP: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LineComment {
    Toggle,
    Add,
    Remove,
}

pub fn cell_width(grapheme: &str, column: usize) -> usize {
    if grapheme == "\t" {
        TAB_STOP - column % TAB_STOP
    } else if grapheme.chars().any(char::is_control) {
        1
    } else {
        grapheme.width().max(1)
    }
}

pub fn display_width(s: &str) -> usize {
    s.graphemes(true).fold(0, |col, g| col + cell_width(g, col))
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub fn grapheme_at_column(line: &str, goal: usize) -> Range<usize> {
    let mut col = 0;
    for (byte, g) in line.grapheme_indices(true) {
        col += cell_width(g, col);
        if col > goal {
            return byte..byte + g.len();
        }
    }
    line.len()..line.len()
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    let bytes = text.as_bytes();
    for (i, &c) in bytes.iter().enumerate() {
        if c == b'\n' || (c == b'\r' && bytes.get(i + 1) != Some(&b'\n')) {
            starts.push(i + 1);
        }
    }
    starts
}

struct Change {
    start: usize,
    removed: String,
    inserted: String,
    before: usize,
    after: usize,
}

#[derive(Clone, Copy)]
struct Anchor {
    at: usize,
    // Double-click and vi visual selections include the grapheme under each endpoint.
    inclusive: bool,
}

pub struct Buffer {
    text: String,
    starts: Vec<usize>,
    pub view: BufferView,
    split: Option<views::Split>,
    wrap_cache: wrap::WrapCache,
    undo: VecDeque<Change>,
    redo: Vec<Change>,
    typing: bool,
    pub revision: u64,
    pub breakpoints: BTreeSet<u32>,
}

impl Buffer {
    pub fn new(text: String) -> Self {
        Self {
            starts: line_starts(&text),
            text,
            view: BufferView::default(),
            split: None,
            wrap_cache: Default::default(),
            undo: VecDeque::new(),
            redo: Vec::new(),
            typing: false,
            revision: 0,
            breakpoints: BTreeSet::new(),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.view.cursor
    }

    pub fn rows(&self) -> usize {
        self.starts.len()
    }

    pub fn row_at(&self, byte: usize) -> usize {
        self.starts.partition_point(|&start| start <= byte) - 1
    }

    pub fn row(&self) -> usize {
        self.row_at(self.view.cursor)
    }

    pub fn start(&self, row: usize) -> usize {
        self.starts[row]
    }

    pub fn line_with_ending(&self, row: usize) -> &str {
        let end = self.starts.get(row + 1).copied().unwrap_or(self.text.len());
        &self.text[self.start(row)..end]
    }

    pub fn line(&self, row: usize) -> &str {
        self.line_with_ending(row).trim_end_matches(['\n', '\r'])
    }

    pub fn end(&self, row: usize) -> usize {
        self.start(row) + self.line(row).len()
    }

    pub fn newline(&self) -> &str {
        if self.rows() == 1 {
            return "\n";
        }
        let row = self.row().min(self.rows() - 2);
        &self.text[self.end(row)..self.start(row + 1)]
    }

    pub fn column(&self) -> usize {
        self.column_at(self.view.cursor)
    }

    pub fn column_at(&self, at: usize) -> usize {
        display_width(&self.text[self.start(self.row_at(at))..at])
    }

    pub fn offset_at_column(&self, row: usize, column: usize) -> usize {
        self.start(row) + grapheme_at_column(self.line(row), column).start
    }

    pub fn selection_anchor(&self) -> usize {
        self.view.anchor.map_or(self.view.cursor, |a| a.at)
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        self.view.selection(self)
    }

    pub fn has_inclusive_selection(&self) -> bool {
        self.view.anchor.is_some_and(|a| a.inclusive)
    }

    pub fn begin_inclusive_selection(&mut self) {
        let mut origin = self.view.cursor;
        if let Some(r) = self.selection() {
            let last = self.previous(r.end);
            if self.view.cursor == r.start {
                origin = last;
            } else {
                origin = r.start;
                self.view.cursor = last;
            }
        }
        self.view.anchor = Some(Anchor {
            at: origin,
            inclusive: true,
        });
    }

    pub fn end_inclusive_selection(&mut self, keep_selection: bool) {
        let Some(anchor) = self.view.anchor.filter(|a| a.inclusive) else {
            return;
        };
        let range = self.selection();
        let head = self.view.cursor;
        self.go(head, false);
        if let Some(range) = range.filter(|_| keep_selection) {
            let (a, b) = if head < anchor.at {
                (range.end, range.start)
            } else {
                (range.start, range.end)
            };
            self.go(a, false);
            self.go(b, true);
        }
    }

    pub fn edit_range(&self) -> Range<usize> {
        self.selection()
            .unwrap_or(self.view.cursor..self.view.cursor)
    }

    fn selected_rows(&self) -> RangeInclusive<usize> {
        let range = self.edit_range();
        // An endpoint at column zero of the following line excludes that line.
        self.row_at(range.start)..=self.row_at(range.end.saturating_sub(1).max(range.start))
    }

    pub fn previous(&self, at: usize) -> usize {
        at - self.text[..at]
            .graphemes(true)
            .next_back()
            .map_or(0, str::len)
    }

    pub fn next(&self, at: usize) -> usize {
        at + self.text[at..].graphemes(true).next().map_or(0, str::len)
    }

    // Insertions can join neighboring characters into one grapheme (or CR and LF).
    // Keep both the stored caret and the on-screen caret on a grapheme boundary.
    fn boundary(&self, at: usize) -> usize {
        let at = self.text.ceil_char_boundary(at.min(self.text.len()));
        let row = self.row_at(at);
        let start = self.start(row);
        let line = self.line(row);
        let local = at - start;
        if local > line.len() {
            return self.start(row + 1);
        }
        if local == 0 || local == line.len() || line.is_ascii() {
            return at;
        }
        start
            + line
                .grapheme_indices(true)
                .find(|(i, _)| *i >= local)
                .map_or(line.len(), |(i, _)| i)
    }

    pub fn go(&mut self, at: usize, select: bool) {
        self.typing = false;
        self.view.anchor = select.then(|| {
            self.view.anchor.unwrap_or(Anchor {
                at: self.view.cursor,
                inclusive: false,
            })
        });
        self.view.cursor = self.boundary(at);
        self.view.preferred_column = None;
        self.view.preferred_wrap_column = None;
    }

    // ProperTee reports one-based lines and zero-based Unicode character columns.
    pub fn go_to_source(&mut self, line: u32, column: u32) {
        // Reveal the reported location even if the user scrolled away from this exact caret.
        self.view.viewport.cursor_when_scrolled = None;
        let row = (line.saturating_sub(1) as usize).min(self.rows() - 1);
        let mut chars = 0;
        for (offset, grapheme) in self.line(row).grapheme_indices(true) {
            chars += grapheme.chars().count();
            if chars > column as usize {
                self.go(self.start(row) + offset, false);
                return;
            }
        }
        self.go(self.end(row), false);
    }

    pub fn vertical(&mut self, delta: isize, select: bool) {
        let column = self.view.preferred_column.unwrap_or_else(|| self.column());
        let row = self.row().saturating_add_signed(delta).min(self.rows() - 1);
        self.go(self.offset_at_column(row, column), select);
        self.view.preferred_column = Some(column);
    }

    pub fn horizontal(&mut self, right: bool, select: bool) {
        let at = match self.selection() {
            Some(range) if !select => {
                if right {
                    range.end
                } else {
                    range.start
                }
            }
            _ if right => self.next(self.view.cursor),
            _ => self.previous(self.view.cursor),
        };
        self.go(at, select);
    }

    pub fn clamp_vi(&mut self) {
        let row = self.row();
        if self.view.cursor == self.end(row)
            && self.view.cursor > self.start(row)
            && (self.has_inclusive_selection() || self.selection().is_none())
        {
            self.view.cursor = self.previous(self.view.cursor);
        }
    }

    pub fn line_chars(&self, right: bool, count: usize) -> usize {
        let row = self.row();
        if right {
            let end = self.end(row);
            self.text[self.view.cursor..end]
                .grapheme_indices(true)
                .nth(count)
                .map_or(end, |(i, _)| self.view.cursor + i)
        } else {
            let start = self.start(row);
            self.text[start..self.view.cursor]
                .grapheme_indices(true)
                .rev()
                .nth(count - 1)
                .map_or(start, |(i, _)| start + i)
        }
    }

    pub fn word(&self, forward: bool, count: usize) -> usize {
        self.word_start(forward, count, false)
    }

    pub fn word_at(&self, at: usize) -> Option<Range<usize>> {
        if !self.text[at..].starts_with(is_word_char) {
            return None;
        }
        self.word_span(at, false)
    }

    // Vi also selects runs of punctuation or whitespace as text objects.
    fn word_span(&self, at: usize, big: bool) -> Option<Range<usize>> {
        let first = self.text[at..].graphemes(true).next()?;
        let class = vi::word_class(first, big);
        let span = |g: &&str| vi::word_class(g, big) == class;
        let start = at
            - self.text[..at]
                .graphemes(true)
                .rev()
                .take_while(span)
                .map(str::len)
                .sum::<usize>();
        let end = at
            + self.text[at..]
                .graphemes(true)
                .take_while(span)
                .map(str::len)
                .sum::<usize>();
        Some(start..end)
    }

    fn word_start(&self, forward: bool, count: usize, big: bool) -> usize {
        let class = |g: &str| vi::word_class(g, big);
        if forward {
            let mut iter = self.text[self.view.cursor..]
                .grapheme_indices(true)
                .peekable();
            for _ in 0..count {
                let Some(&(_, first)) = iter.peek() else {
                    break;
                };
                let group = class(first);
                while iter.next_if(|(_, g)| class(g) == group).is_some() {}
                while iter.next_if(|(_, g)| class(g) == 0).is_some() {}
            }
            iter.next()
                .map_or(self.text.len(), |(i, _)| self.view.cursor + i)
        } else {
            let mut iter = self.text[..self.view.cursor]
                .grapheme_indices(true)
                .rev()
                .peekable();
            let mut start = self.view.cursor;
            for _ in 0..count {
                while iter.next_if(|(_, g)| class(g) == 0).is_some() {}
                let Some((i, first)) = iter.next() else {
                    return 0;
                };
                start = i;
                let group = class(first);
                while let Some((i, _)) = iter.next_if(|(_, g)| class(g) == group) {
                    start = i;
                }
            }
            start
        }
    }

    fn splice(&mut self, range: Range<usize>, value: &str, cursor: usize) {
        // Typing within a line preserves all line numbers and breakpoints.
        // Keep the full update for split views and edits that can join CR + LF.
        if self.split.is_none()
            && !value.contains(['\r', '\n'])
            && !self.text[range.clone()].contains(['\r', '\n'])
            && !self.text[..range.start].ends_with('\r')
        {
            let next = self.row_at(range.start) + 1;
            self.text.replace_range(range.clone(), value);
            if value.len() != range.len() {
                for offset in &mut self.starts[next..] {
                    *offset = *offset - range.len() + value.len();
                }
            }
        } else {
            self.splice_lines(range, value);
        }
        self.go(cursor, false);
        self.revision = self.revision.wrapping_add(1);
    }

    fn splice_lines(&mut self, range: Range<usize>, value: &str) {
        let old_len = self.text.len();
        let first_row = self.row_at(range.start);
        let tracked = self
            .split
            .as_ref()
            .map(|_| views::changed_span(range.start, &self.text[range.clone()], value));
        self.text.replace_range(range.clone(), value);
        let old_starts = std::mem::replace(&mut self.starts, line_starts(&self.text));
        if let Some((changed, inserted)) = tracked {
            self.update_other_view(changed, inserted, &old_starts);
        }
        if !self.breakpoints.is_empty() {
            let replacement_end = range.start + value.len();
            let last_row = self.row_at(replacement_end);
            self.breakpoints = self
                .breakpoints
                .iter()
                .filter_map(|&line| {
                    let row = line as usize - 1;
                    let byte = old_starts[row];
                    let new_row = if byte < range.start {
                        self.row_at(byte)
                    } else if byte >= range.end {
                        self.row_at(replacement_end + (byte - range.end))
                    } else if value.is_empty()
                        && self.rows() < old_starts.len()
                        && old_starts.get(row + 1).copied().unwrap_or(old_len) <= range.end
                    {
                        return None; // the entire marked line was removed
                    } else {
                        // For a rewritten block (e.g. Format), retain relative line numbers.
                        (self.row_at(range.start) + row - first_row).min(last_row)
                    };
                    u32::try_from(new_row + 1).ok()
                })
                .collect();
        }
    }

    pub fn toggle_breakpoint(&mut self) -> bool {
        let Ok(line) = u32::try_from(self.row() + 1) else {
            return false;
        };
        if self.breakpoints.remove(&line) {
            false
        } else {
            self.breakpoints.insert(line);
            true
        }
    }

    pub fn replace(&mut self, range: Range<usize>, value: &str, cursor: usize) {
        if &self.text[range.clone()] == value {
            self.go(cursor, false);
            return;
        }
        let change = Change {
            start: range.start,
            removed: self.text[range.clone()].to_owned(),
            inserted: value.to_owned(),
            before: self.view.cursor,
            after: cursor,
        };
        self.splice(range, value, cursor);
        self.redo.clear();
        if self.undo.len() == 1000 {
            self.undo.pop_front();
        }
        self.undo.push_back(change);
    }

    pub fn insert(&mut self, value: &str) {
        let range = self.edit_range();
        let after = range.start + value.len();
        self.replace(range, value, after);
    }

    pub fn indent_lines(&mut self, outdent: bool) {
        let selected = self.edit_range();
        let rows = self.selected_rows();
        let start = self.start(*rows.start());
        let last = *rows.end();
        let end = self.end(last);
        let mut value = String::new();
        let mut cursor = self.view.cursor;
        for row in rows {
            let line = self.line(row);
            if outdent {
                let remove = if line.starts_with('\t') {
                    1
                } else {
                    line.bytes()
                        .take(TAB_STOP)
                        .take_while(|&b| b == b' ')
                        .count()
                };
                value.push_str(&line[remove..]);
                if selected.is_empty() {
                    cursor = cursor.saturating_sub(remove).max(start);
                }
            } else {
                value.push_str("    ");
                value.push_str(line);
                if selected.is_empty() {
                    cursor += TAB_STOP;
                }
            }
            if row < last {
                value.push_str(&self.text[self.end(row)..self.start(row + 1)]);
            }
        }
        let selection_end = start + value.len() + selected.end.saturating_sub(end);
        let reverse = self.view.cursor == selected.start;
        if !selected.is_empty() {
            cursor = if reverse { start } else { selection_end };
        }
        self.replace(start..end, &value, cursor);
        if !selected.is_empty() {
            self.view.anchor = Some(Anchor {
                at: if reverse { selection_end } else { start },
                inclusive: false,
            });
        }
    }

    pub fn comment_lines(&mut self, action: LineComment, prefix: &str) {
        // Comment edits rebase the two half-open selection boundaries.
        self.end_inclusive_selection(true);
        let rows = self.selected_rows();
        let marker = prefix.trim_end();
        let body = |row| self.line(row).trim_start_matches([' ', '\t']);
        let remove = match action {
            LineComment::Add => false,
            LineComment::Remove => true,
            LineComment::Toggle => rows
                .clone()
                .map(body)
                .all(|s| s.is_empty() || s.starts_with(marker)),
        };
        let prefix = if remove { "" } else { prefix };
        let mut edits = rows
            .filter_map(|row| {
                let content = body(row);
                if content.is_empty() || (action == LineComment::Add && content.starts_with(marker))
                {
                    return None;
                }
                let removed = if remove {
                    let rest = content.strip_prefix(marker)?;
                    marker.len() + usize::from(rest.starts_with(' '))
                } else {
                    0
                };
                Some((self.end(row) - content.len(), removed))
            })
            .peekable();
        let Some(&(start, _)) = edits.peek() else {
            return;
        };
        let mut copied = start;
        let mut replacement = String::new();
        let mut cursor = self.view.cursor;
        let mut anchor = self.selection_anchor();
        let selected = anchor != cursor;
        for (at, removed) in edits {
            replacement.push_str(&self.text[copied..at]);
            let marker = start + replacement.len();
            replacement.push_str(prefix);
            copied = at + removed;
            // A selection edge at the insertion stays there. A lone caret follows its code.
            for pos in [&mut anchor, &mut cursor] {
                if *pos > marker || (*pos == marker && !selected) {
                    *pos = marker + prefix.len() + pos.saturating_sub(marker + removed);
                }
            }
        }
        self.replace(start..copied, &replacement, cursor);
        if selected {
            let anchor = self.boundary(anchor);
            self.view.anchor = (anchor != self.view.cursor).then_some(Anchor {
                at: anchor,
                inclusive: false,
            });
        }
    }

    pub fn end_typing(&mut self) {
        self.typing = false;
    }

    // Continue a vi change (e.g. cw) in the same undo record as its replacement text.
    pub fn continue_typing(&mut self) {
        self.typing = true;
    }

    pub fn type_char(&mut self, c: char) {
        let range = self.edit_range();
        let mut bytes = [0; 4];
        let value = c.encode_utf8(&mut bytes);
        let after = range.start + value.len();
        let append = self.typing
            && range.is_empty()
            && self.undo.back().is_some_and(|last| {
                (last.start..=last.start + last.inserted.len()).contains(&range.start)
            });
        let revision = self.revision;
        if append {
            let at = range.start;
            self.splice(range, value, after);
            let last = self.undo.back_mut().expect("the typing edit is in history");
            last.inserted.insert(at - last.start, c);
            last.after = after;
        } else {
            self.replace(range, value, after);
        }
        self.typing = self.revision != revision;
    }

    pub fn delete(&mut self, backward: bool) {
        let range = self.selection().unwrap_or_else(|| {
            if backward {
                self.previous(self.view.cursor)..self.view.cursor
            } else {
                self.view.cursor..self.next(self.view.cursor)
            }
        });
        let after = range.start;
        self.replace(range, "", after);
    }

    pub fn undo(&mut self, count: usize) {
        for _ in 0..count {
            let Some(c) = self.undo.pop_back() else { break };
            self.splice(c.start..c.start + c.inserted.len(), &c.removed, c.before);
            self.redo.push(c);
        }
    }

    pub fn redo(&mut self, count: usize) {
        for _ in 0..count {
            let Some(c) = self.redo.pop() else { break };
            self.splice(c.start..c.start + c.removed.len(), &c.inserted, c.after);
            self.undo.push_back(c);
        }
    }
}
