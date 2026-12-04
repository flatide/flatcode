//! Logical output lines and their display-row boundaries at the current pane width.
use crate::buffer::cell_width;
use std::collections::VecDeque;
use std::ops::{Deref, Range};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug)]
pub struct OutputHistory {
    lines: VecDeque<String>,
    // Byte offsets of continuation rows. Short and empty lines need no allocation.
    breaks: VecDeque<Vec<usize>>,
    pub rows: usize,
    pub width: usize,
}

impl Deref for OutputHistory {
    type Target = VecDeque<String>;

    fn deref(&self) -> &Self::Target {
        &self.lines
    }
}

impl OutputHistory {
    pub fn new(width: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            breaks: VecDeque::new(),
            rows: 0,
            width: width.max(1),
        }
    }

    fn wrap(line: &str, width: usize) -> Vec<usize> {
        let mut breaks = Vec::new();
        let mut col = 0;
        for (byte, g) in line.grapheme_indices(true) {
            if col > 0 && col + cell_width(g, col) > width {
                breaks.push(byte);
                col = 0;
            }
            col += cell_width(g, col);
        }
        breaks
    }

    pub fn push(&mut self, line: String) -> usize {
        if self.lines.len() == super::OUTPUT_LINES {
            self.lines.pop_front();
            self.rows -= 1 + self.breaks.pop_front().unwrap().len();
        }
        let breaks = Self::wrap(&line, self.width);
        let added = 1 + breaks.len();
        self.rows += added;
        self.breaks.push_back(breaks);
        self.lines.push_back(line);
        added
    }

    pub fn segment(&self, mut row: usize) -> Option<(usize, Range<usize>)> {
        for (line, breaks) in self.breaks.iter().enumerate() {
            if row <= breaks.len() {
                let start = if row == 0 { 0 } else { breaks[row - 1] };
                let end = breaks.get(row).copied().unwrap_or(self.lines[line].len());
                return Some((line, start..end));
            }
            row -= breaks.len() + 1;
        }
        None
    }

    pub fn reflow(&mut self, width: usize, scroll: usize) -> usize {
        // Keep the last visible source position in view when reading scrollback.
        let anchor = (scroll > 0)
            .then(|| self.segment(self.rows.saturating_sub(scroll + 1)))
            .flatten();
        self.width = width;
        self.rows = 0;
        let mut bottom = 0;
        for (index, (line, breaks)) in self.lines.iter().zip(&mut self.breaks).enumerate() {
            *breaks = Self::wrap(line, width);
            if let Some((row, span)) = &anchor {
                if index == *row {
                    bottom = self.rows
                        + breaks.partition_point(|&b| b <= span.end.saturating_sub(1))
                        + 1;
                }
            }
            self.rows += breaks.len() + 1;
        }
        if anchor.is_some() {
            self.rows - bottom
        } else {
            0
        }
    }
}
