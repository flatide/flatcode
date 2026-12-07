use super::{cell_width, Buffer};
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy)]
pub struct DisplayLine {
    pub row: usize,
    pub start: usize,
    pub column: usize,
}

pub struct WrappedLines {
    width: usize,
    revision: u64,
    lines: Vec<DisplayLine>,
}

// The two views of a split buffer may wrap at different widths.
#[derive(Default)]
pub(super) struct WrapCache(RefCell<[Option<Rc<WrappedLines>>; 2]>);

impl WrappedLines {
    fn new(buffer: &Buffer, width: usize) -> Self {
        let mut lines = Vec::with_capacity(buffer.rows());
        for row in 0..buffer.rows() {
            let start = buffer.start(row);
            lines.push(DisplayLine {
                row,
                start,
                column: 0,
            });
            let text = buffer.line(row);
            // Without tabs, UTF-8 byte length bounds the number of display cells.
            if text.len() <= width && !text.as_bytes().contains(&b'\t') {
                continue;
            }
            let mut column = 0;
            let mut left = 0;
            for (byte, g) in text.grapheme_indices(true) {
                let size = cell_width(g, column);
                if column > left && column - left + size > width {
                    lines.push(DisplayLine {
                        row,
                        start: start + byte,
                        column,
                    });
                    left = column;
                }
                column += size;
            }
        }
        Self {
            width,
            revision: buffer.revision,
            lines,
        }
    }

    pub fn index(&self, byte: usize) -> usize {
        self.lines.partition_point(|line| line.start <= byte) - 1
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn line(&self, index: usize) -> DisplayLine {
        self.lines[index]
    }

    pub fn bytes(&self, buffer: &Buffer, index: usize) -> Range<usize> {
        let line = self.line(index);
        let next = self
            .lines
            .get(index + 1)
            .filter(|next| next.row == line.row);
        line.start..next.map_or_else(|| buffer.end(line.row), |next| next.start)
    }

    pub fn offset(&self, buffer: &Buffer, index: usize, x: usize) -> usize {
        let bytes = self.bytes(buffer, index);
        let left = self.line(index).column;
        let mut column = left;
        for (offset, g) in buffer.text()[bytes.clone()].grapheme_indices(true) {
            column += cell_width(g, column);
            if column - left > x {
                return bytes.start + offset;
            }
        }
        bytes.end
    }
}

impl Buffer {
    pub fn wrapped_lines(&self, width: usize) -> Rc<WrappedLines> {
        let mut cache = self.wrap_cache.0.borrow_mut();
        if let Some(hit) = cache
            .iter()
            .flatten()
            .find(|w| w.width == width && w.revision == self.revision)
        {
            return Rc::clone(hit);
        }
        let wrapped = Rc::new(WrappedLines::new(self, width));
        cache.rotate_right(1);
        cache[0] = Some(Rc::clone(&wrapped));
        wrapped
    }

    pub fn vertical_screen(&mut self, delta: isize, select: bool) {
        let Some(width) = self.view.wrap_width else {
            return self.vertical(delta, select);
        };
        let lines = self.wrapped_lines(width);
        let index = lines.index(self.cursor());
        let x = self
            .view
            .preferred_wrap_column
            .unwrap_or_else(|| (self.column() - lines.line(index).column).min(width - 1));
        let target = index.saturating_add_signed(delta).min(lines.len() - 1);
        let mut at = lines.offset(self, target, x);
        // Padding before a wide glyph belongs to this screen row during vertical motion.
        if lines.index(at) > target {
            at = self.previous(at);
        }
        self.go(at, select);
        self.view.preferred_wrap_column = Some(x);
    }
}
