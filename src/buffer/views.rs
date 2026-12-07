use super::{Anchor, Buffer};
use std::mem;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Viewport {
    pub top: usize,
    pub left: usize,
    // Byte offset within the top logical line when viewing a soft wrap.
    pub wrap_offset: usize,
    // A wheel gesture can leave this view's caret outside the viewport.
    pub cursor_when_scrolled: Option<usize>,
}

#[derive(Clone, Copy, Default)]
pub struct BufferView {
    pub(super) cursor: usize,
    pub(super) anchor: Option<Anchor>,
    pub(super) preferred_column: Option<usize>,
    pub(super) preferred_wrap_column: Option<usize>,
    pub viewport: Viewport,
    pub(super) wrap_width: Option<usize>,
}

impl BufferView {
    pub fn set_wrap_width(&mut self, width: Option<usize>) {
        if self.wrap_width != width {
            self.preferred_column = None;
            self.preferred_wrap_column = None;
            self.wrap_width = width;
        }
    }

    pub fn wraps(&self) -> bool {
        self.wrap_width.is_some()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn selection(&self, buffer: &Buffer) -> Option<Range<usize>> {
        let a = self.anchor?;
        let start = a.at.min(self.cursor);
        let last = a.at.max(self.cursor);
        let end = if a.inclusive { buffer.next(last) } else { last };
        (start < end).then_some(start..end)
    }
}

pub(super) struct Split {
    focused: Side,
    other: BufferView,
}

// Bulk edits such as Replace All can submit a whole document. Keep positions
// in the unchanged prefix and suffix attached to their original text.
pub(super) fn changed_span(start: usize, old: &str, new: &str) -> (Range<usize>, usize) {
    let shared_bytes = |(a, b): (char, char)| (a == b).then_some(a.len_utf8());
    let prefix: usize = old.chars().zip(new.chars()).map_while(shared_bytes).sum();
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .map_while(shared_bytes)
        .sum();
    (
        start + prefix..start + old.len() - suffix,
        new.len() - prefix - suffix,
    )
}

impl Buffer {
    pub fn split_side(&self) -> Option<Side> {
        self.split.as_ref().map(|s| s.focused)
    }

    pub fn open_split(&mut self) {
        self.split.get_or_insert(Split {
            focused: Side::Right,
            other: self.view,
        });
    }

    pub fn close_split(&mut self) {
        self.split = None;
    }

    pub fn focus_side(&mut self, side: Side) {
        if let Some(split) = &mut self.split {
            if split.focused != side {
                mem::swap(&mut split.other, &mut self.view);
                split.focused = side;
            }
        }
    }

    pub fn view_on(&self, side: Side) -> &BufferView {
        match &self.split {
            Some(split) if split.focused != side => &split.other,
            _ => &self.view,
        }
    }

    pub fn view_on_mut(&mut self, side: Side) -> &mut BufferView {
        match &mut self.split {
            Some(split) if split.focused != side => &mut split.other,
            _ => &mut self.view,
        }
    }

    // The inactive pane tracks document positions through every splice, including undo and redo.
    pub(super) fn update_other_view(
        &mut self,
        range: Range<usize>,
        inserted: usize,
        old_starts: &[usize],
    ) {
        let Some(mut split) = self.split.take() else {
            return;
        };
        let view = &mut split.other;
        let new_end = range.start + inserted;
        let old_row = |at| old_starts.partition_point(|&start| start <= at) - 1;
        let rebase = |at: usize, before_insert: bool| {
            let new =
                if at < range.start || (before_insert && range.is_empty() && at == range.start) {
                    at
                } else if at >= range.end {
                    new_end + (at - range.end)
                } else {
                    // Preserve relative lines and columns inside a rewritten block (e.g. Format).
                    let row = old_row(at);
                    let new_row = (self.row_at(range.start) + row - old_row(range.start))
                        .min(self.row_at(new_end));
                    (self.start(new_row) + (at - old_starts[row]))
                        .min(self.end(new_row))
                        .clamp(range.start, new_end)
                };
            self.boundary(new)
        };
        let was_scrolled = view.viewport.cursor_when_scrolled == Some(view.cursor);
        let selection_end = view
            .anchor
            .filter(|a| !a.inclusive && a.at != view.cursor)
            .map(|a| a.at.max(view.cursor));
        view.cursor = rebase(view.cursor, selection_end == Some(view.cursor));
        if let Some(anchor) = &mut view.anchor {
            anchor.at = rebase(anchor.at, selection_end == Some(anchor.at));
        }
        let old_row = view.viewport.top.min(old_starts.len() - 1);
        let old_end = old_starts
            .get(old_row + 1)
            .map_or_else(|| self.text.len() - inserted + range.len(), |next| next - 1);
        let top = (old_starts[old_row] + view.viewport.wrap_offset).min(old_end);
        let top = rebase(top, false);
        view.viewport.top = self.row_at(top);
        if view.viewport.wrap_offset > 0 {
            view.viewport.wrap_offset = top - self.start(view.viewport.top);
        }
        if view.viewport.left > 0 {
            view.viewport.left = view.viewport.left.min(self.column_at(view.cursor));
        }
        view.viewport.cursor_when_scrolled = was_scrolled.then_some(view.cursor);
        self.split = Some(split);
    }
}
