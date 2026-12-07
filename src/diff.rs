use crate::buffer::{display_width, Buffer};
use std::collections::HashMap;
use std::ops::Range;

#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub left: Option<usize>,
    pub right: Option<usize>,
    pub changed: bool,
}

pub struct DiffLine<'a> {
    pub number: usize,
    pub text: &'a str,
    pub note: &'static str,
}

const NO_EOL: &str = "  [no EOL]";

impl<'a> DiffLine<'a> {
    fn new(buffer: &'a Buffer, row: usize) -> Self {
        let raw = buffer.line_with_ending(row);
        let text = buffer.line(row);
        let note = match &raw[text.len()..] {
            "\r\n" => "  [CRLF]",
            "\n" => "  [LF]",
            "\r" => "  [CR]",
            _ => NO_EOL,
        };
        Self {
            number: row + 1,
            text,
            note,
        }
    }
}

impl Row {
    pub fn lines<'a>(&self, left: &'a Buffer, right: &'a Buffer) -> [Option<DiffLine<'a>>; 2] {
        let mut sides = [
            self.left.map(|i| DiffLine::new(left, i)),
            self.right.map(|j| DiffLine::new(right, j)),
        ];
        let show_endings = match &sides {
            [Some(l), Some(r)] => l.note != r.note,
            [Some(line), None] | [None, Some(line)] => line.note == NO_EOL,
            [None, None] => false,
        };
        if !show_endings {
            for line in sides.iter_mut().flatten() {
                line.note = "";
            }
        }
        sides
    }
}

pub struct Diff {
    pub right_tab: usize,
    pub rows: Vec<Row>,
    pub changes: Vec<Range<usize>>,
    pub cursor: usize,
    pub top: usize,
    pub column: usize,
    max_width: usize,
}

fn line_ids<'a>(buffer: &'a Buffer, ids: &mut HashMap<&'a str, usize>) -> Vec<usize> {
    (0..buffer.rows())
        .map(|row| buffer.line_with_ending(row))
        .take_while(|line| !line.is_empty()) // The editable row after a final newline has no bytes.
        .map(|raw| {
            // Align the source text even if the other file uses different line endings.
            let line = raw.trim_end_matches(['\r', '\n']);
            let next = ids.len();
            *ids.entry(line).or_insert(next)
        })
        .collect()
}

// Find a longest common subsequence for a small gap. The caller bounds the table size.
fn match_small(left: &[usize], right: &[usize], matches: &mut [Option<usize>], offset: usize) {
    let stride = right.len() + 1;
    let mut lengths = vec![0u16; (left.len() + 1) * stride];
    for (i, &a) in left.iter().enumerate().rev() {
        for (j, &b) in right.iter().enumerate().rev() {
            let at = i * stride + j;
            lengths[at] = if a == b {
                1 + lengths[at + stride + 1]
            } else {
                lengths[at + stride].max(lengths[at + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < left.len() && j < right.len() {
        if left[i] == right[j] {
            matches[i] = Some(offset + j);
            i += 1;
            j += 1;
        } else if lengths[(i + 1) * stride + j] >= lengths[i * stride + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
}

#[derive(Default)]
struct Occurrences {
    count: usize,
    nearest: usize,
}

impl Occurrences {
    fn record(&mut self, index: usize, center: usize) {
        if self.count == 0 || index.abs_diff(center) < self.nearest.abs_diff(center) {
            self.nearest = index;
        }
        self.count += 1;
    }
}

// Split large gaps at a rare shared line. Prefer a central occurrence so repeated
// code and blank lines can still be aligned without a file-sized quadratic table.
fn anchor(left: &[usize], right: &[usize]) -> Option<(usize, usize)> {
    let (mid_l, mid_r) = (left.len() / 2, right.len() / 2);
    let mut counts: HashMap<usize, (Occurrences, Occurrences)> = HashMap::new();
    for (i, &id) in left.iter().enumerate() {
        counts.entry(id).or_default().0.record(i, mid_l);
    }
    for (j, id) in right.iter().enumerate() {
        if let Some((_, count)) = counts.get_mut(id) {
            count.record(j, mid_r);
        }
    }
    counts
        .values()
        .filter(|(_, r)| r.count > 0)
        .min_by_key(|(l, r)| {
            (
                l.count.max(r.count),
                l.nearest.abs_diff(mid_l) + r.nearest.abs_diff(mid_r),
                l.nearest,
            )
        })
        .map(|(l, r)| (l.nearest, r.nearest))
}

fn matching_lines(left: &[usize], right: &[usize]) -> Vec<Option<usize>> {
    let mut matches = vec![None; left.len()];
    let mut pending = vec![(0..left.len(), 0..right.len())];
    while let Some((mut a, mut b)) = pending.pop() {
        while !a.is_empty() && !b.is_empty() && left[a.start] == right[b.start] {
            matches[a.start] = Some(b.start);
            a.start += 1;
            b.start += 1;
        }
        while !a.is_empty() && !b.is_empty() && left[a.end - 1] == right[b.end - 1] {
            a.end -= 1;
            b.end -= 1;
            matches[a.end] = Some(b.end);
        }
        if a.is_empty() || b.is_empty() {
            continue;
        }
        if a.len().saturating_mul(b.len()) <= 16_384 {
            match_small(
                &left[a.clone()],
                &right[b.clone()],
                &mut matches[a],
                b.start,
            );
        } else if let Some((i, j)) = anchor(&left[a.clone()], &right[b.clone()]) {
            let (i, j) = (a.start + i, b.start + j);
            matches[i] = Some(j);
            pending.push((i + 1..a.end, j + 1..b.end));
            pending.push((a.start..i, b.start..j));
        }
    }
    matches
}

impl Diff {
    pub fn page(height: u16) -> usize {
        usize::from(height.saturating_sub(2)).max(1)
    }

    pub fn new(left: &Buffer, right: &Buffer, right_tab: usize, page: usize) -> Self {
        let mut ids = HashMap::new();
        let (a, b) = (line_ids(left, &mut ids), line_ids(right, &mut ids));
        let matched = matching_lines(&a, &b);
        let mut rows = Vec::new();
        let (mut l, mut r) = (0, 0);
        // The sentinel flushes the final changed block, including a wholly empty side.
        for (i, j) in matched
            .into_iter()
            .enumerate()
            .filter_map(|(i, j)| j.map(|j| (i, j)))
            .chain(std::iter::once((a.len(), b.len())))
        {
            let (removed, added) = (l..i, r..j);
            for offset in 0..removed.len().max(added.len()) {
                rows.push(Row {
                    left: (offset < removed.len()).then(|| l + offset),
                    right: (offset < added.len()).then(|| r + offset),
                    changed: true,
                });
            }
            if i < a.len() {
                rows.push(Row {
                    left: Some(i),
                    right: Some(j),
                    changed: left.line_with_ending(i) != right.line_with_ending(j),
                });
                (l, r) = (i + 1, j + 1);
            }
        }
        let mut changes = Vec::new();
        let mut start = 0;
        for group in rows.chunk_by(|a, b| a.changed == b.changed) {
            if group[0].changed {
                changes.push(start..start + group.len());
            }
            start += group.len();
        }
        let max_width = rows
            .iter()
            .flat_map(|row| row.lines(left, right))
            .flatten()
            .map(|line| display_width(line.text) + line.note.len())
            .max()
            .unwrap_or(0);
        let cursor = changes.first().map_or(0, |range| range.start);
        let mut diff = Self {
            right_tab,
            rows,
            changes,
            cursor,
            top: 0,
            column: 0,
            max_width,
        };
        diff.reveal_change(page);
        diff
    }

    pub fn fit(&mut self, page: usize) {
        let page = page.max(1);
        self.top = self
            .top
            .min(self.cursor)
            .max((self.cursor + 1).saturating_sub(page))
            .min(self.rows.len().saturating_sub(page));
    }

    pub fn move_to(&mut self, row: usize, page: usize) {
        self.cursor = row.min(self.rows.len().saturating_sub(1));
        self.fit(page);
    }

    pub fn scroll(&mut self, delta: isize, page: usize) {
        self.top = self
            .top
            .saturating_add_signed(delta)
            .min(self.rows.len().saturating_sub(page));
        self.move_to(self.cursor.saturating_add_signed(delta), page);
    }

    pub fn gutter(&self, width: usize, show_line_numbers: bool) -> usize {
        let digits = self.rows.len().max(1).ilog10() as usize + 1;
        if show_line_numbers && width >= digits + 4 {
            digits + 3
        } else {
            width.min(1)
        }
    }

    pub fn pan(&mut self, delta: isize, width: u16, show_line_numbers: bool) {
        let pane = usize::from(width.saturating_sub(1)) / 2;
        let content = pane
            .saturating_sub(self.gutter(pane, show_line_numbers))
            .max(1);
        self.column = self
            .column
            .saturating_add_signed(delta)
            .min(self.max_width.saturating_sub(content));
    }

    fn reveal_change(&mut self, page: usize) {
        self.top = self.cursor.saturating_sub((page / 3).min(3));
        self.fit(page);
    }

    pub fn jump(&mut self, forward: bool, page: usize) {
        if self.changes.is_empty() {
            return;
        }
        let next = if forward {
            self.changes
                .partition_point(|change| change.start <= self.cursor)
                % self.changes.len()
        } else {
            let index = self
                .changes
                .partition_point(|change| change.end <= self.cursor);
            index.checked_sub(1).unwrap_or(self.changes.len() - 1)
        };
        self.cursor = self.changes[next].start;
        self.reveal_change(page);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insertions_deletions_and_replacements_keep_common_lines_aligned() {
        let left = Buffer::new("head\nold1\nold2\nkeep\nremoved\ntail\n".into());
        let right = Buffer::new("added\nhead\nnew\nkeep\ntail\nend\n".into());
        let mut diff = Diff::new(&left, &right, 1, 3);
        let positions: Vec<_> = diff.rows.iter().map(|row| (row.left, row.right)).collect();
        assert_eq!(
            positions,
            [
                (None, Some(0)),
                (Some(0), Some(1)),
                (Some(1), Some(2)),
                (Some(2), None),
                (Some(3), Some(3)),
                (Some(4), None),
                (Some(5), Some(4)),
                (None, Some(5)),
            ]
        );
        assert_eq!(diff.changes, [0..1, 2..4, 5..6, 7..8]);
        for row in [2, 5, 7, 0] {
            diff.jump(true, 3);
            assert_eq!(diff.cursor, row);
            assert!((diff.top..diff.top + 3).contains(&row));
        }
        diff.jump(false, 3);
        assert_eq!((diff.cursor, diff.top), (7, 5));
        diff.move_to(3, 3);
        diff.jump(false, 3);
        assert_eq!(diff.cursor, 0);
    }

    #[test]
    fn empty_files_and_line_endings_have_distinct_visible_diffs() {
        let empty = Buffer::new(String::new());
        let blank_line = Buffer::new("\n".into());
        assert!(Diff::new(&empty, &empty, 0, 1).rows.is_empty());
        assert_eq!(
            Diff::new(&empty, &blank_line, 1, 1).rows,
            [Row {
                left: None,
                right: Some(0),
                changed: true
            }]
        );
        let left = Buffer::new("한\r\n\n끝".into());
        let right = Buffer::new("추가\n한\n\r끝\r\n".into());
        let diff = Diff::new(&left, &right, 1, 8);
        assert_eq!(diff.rows.len(), 4);
        assert!(diff.rows.iter().all(|row| row.changed));
        assert_eq!(diff.rows[0].left, None);
        for (row, notes) in diff.rows[1..].iter().zip([
            ["  [CRLF]", "  [LF]"],
            ["  [LF]", "  [CR]"],
            [NO_EOL, "  [CRLF]"],
        ]) {
            let [l, r] = row.lines(&left, &right).map(Option::unwrap);
            assert_eq!(l.text, r.text);
            assert_eq!([l.note, r.note], notes);
        }
        assert!(Diff::new(&left, &left, 0, 1).changes.is_empty());
    }

    #[test]
    fn large_files_with_repeated_lines_keep_their_shared_middle() {
        let left: Vec<_> = (0..4000).map(|i| if i % 4 == 0 { i } else { 1 }).collect();
        let mut right = vec![5000, 5001];
        right.extend_from_slice(&left);
        right.insert(1502, 5002);
        right.push(5003);
        let matches = matching_lines(&left, &right);
        for (i, at) in matches.into_iter().enumerate() {
            assert_eq!(at, Some(i + 2 + usize::from(i >= 1500)));
        }
        assert!(matching_lines(&[1; 1000], &[2; 1000])
            .iter()
            .all(Option::is_none));
    }
}
