use super::{Anchor, Buffer};
use reedline::{
    Direction, FindStop, MotionTarget, TextObject, TextObjectBracket, TextObjectQuote,
    TextObjectScope, TextObjectType, WordEdge, WordKind,
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

pub(super) fn word_class(g: &str, big: bool) -> u8 {
    match g.chars().next() {
        Some(c) if c.is_whitespace() => 0,
        Some(c) if big || c.is_alphanumeric() || c == '_' => 1,
        _ => 2,
    }
}

impl Buffer {
    pub fn in_visual(&self) -> bool {
        self.view.anchor.is_some_and(|a| a.inclusive)
    }

    pub fn begin_visual(&mut self) {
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

    pub fn leave_visual(&mut self, keep_selection: bool) {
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

    pub fn swap_visual_ends(&mut self) {
        if let Some(a) = &mut self.view.anchor {
            std::mem::swap(&mut a.at, &mut self.view.cursor);
            self.view.preferred_column = None;
            self.view.preferred_wrap_column = None;
        }
    }

    fn word_end(&self, from: usize, n: usize, big: bool) -> usize {
        let mut iter = self.text[from..].grapheme_indices(true).peekable();
        let mut last = self.view.cursor;
        for _ in 0..n {
            while iter.next_if(|(_, g)| word_class(g, big) == 0).is_some() {}
            let Some((i, g)) = iter.next() else { break };
            last = from + i;
            let class = word_class(g, big);
            while let Some((i, _)) = iter.next_if(|(_, g)| word_class(g, big) == class) {
                last = from + i;
            }
        }
        last
    }

    pub fn change_word_range(&self, count: usize, big: bool) -> Range<usize> {
        let end = if self.text[self.view.cursor..].starts_with(char::is_whitespace) {
            self.word_start(true, count, big)
        } else {
            self.next(self.word_end(self.view.cursor, count, big))
        };
        self.view.cursor..end
    }

    pub fn vi_target(
        &self,
        target: MotionTarget,
        count: Option<usize>,
        repeat_find: bool,
    ) -> Option<usize> {
        use Direction::*;
        let n = count.unwrap_or(1);
        let row = self.row();
        let down = |delta| row.saturating_add(delta).min(self.rows() - 1);
        Some(match target {
            MotionTarget::Grapheme(dir) => self.line_chars(dir == Forward, n),
            MotionTarget::BufferEdge(dir) => {
                let line = count.map_or(if dir == Forward { self.rows() } else { 1 }, |n| {
                    n.min(self.rows())
                });
                self.start(line - 1)
            }
            MotionTarget::Line(Forward) => self.start(down(n)),
            MotionTarget::Line(Backward) => self.start(row.saturating_sub(n)),
            MotionTarget::LineEdge(Forward) => self.end(down(n - 1)),
            MotionTarget::LineEdge(Backward) => self.start(row),
            MotionTarget::LineStartNonBlank => self.end(row) - self.line(row).trim_start().len(),
            MotionTarget::Word {
                kind,
                direction,
                edge,
            } => {
                let big = kind == WordKind::LongWord;
                if edge == WordEdge::Start {
                    self.word_start(direction == Forward, n, big)
                } else {
                    // e/E advance at least one grapheme before looking for the word end.
                    self.word_end(self.next(self.view.cursor), n, big)
                }
            }
            MotionTarget::Find {
                ch,
                direction,
                stop,
            } => {
                let skip_adjacent = repeat_find && stop == FindStop::Before;
                let at = if direction == Forward {
                    let start = self.next(self.view.cursor).min(self.end(row));
                    start
                        + self.text[start..self.end(row)]
                            .grapheme_indices(true)
                            .filter(|(i, g)| g.starts_with(ch) && !(skip_adjacent && *i == 0))
                            .nth(n - 1)?
                            .0
                } else {
                    self.start(row)
                        + self.text[self.start(row)..self.view.cursor]
                            .grapheme_indices(true)
                            .rev()
                            .filter(|(i, g)| {
                                g.starts_with(ch)
                                    && !(skip_adjacent
                                        && self.start(row) + i + g.len() == self.view.cursor)
                            })
                            .nth(n - 1)?
                            .0
                };
                match (stop, direction) {
                    (FindStop::Before, Forward) => self.previous(at),
                    (FindStop::Before, Backward) => self.next(at),
                    _ => at,
                }
            }
            MotionTarget::Position(at) => self.boundary(at),
        })
    }

    pub fn vi_text_object(&self, object: TextObject) -> Option<Range<usize>> {
        use TextObjectBracket as B;
        use TextObjectQuote as Q;
        use TextObjectType::*;
        let around = object.scope == TextObjectScope::Around;
        let pairs: &[(char, char)] = match object.object_type {
            Word | BigWord => {
                let big = matches!(object.object_type, BigWord);
                let at = self.view.cursor;
                let first = self.text[at..].graphemes(true).next()?;
                let class = word_class(first, big);
                let span = |g: &&str| word_class(g, big) == class;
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
                if around && class != 0 {
                    let trailing = self.text[end..].len()
                        - self.text[end..].trim_start_matches([' ', '\t']).len();
                    if trailing > 0 {
                        return Some(start..end + trailing);
                    }
                    return Some(self.text[..start].trim_end_matches([' ', '\t']).len()..end);
                }
                return Some(start..end);
            }
            Brackets(B::All) => &[('(', ')'), ('[', ']'), ('{', '}'), ('<', '>')],
            Brackets(B::Parenthesis) => &[('(', ')')],
            Brackets(B::SquareBracket) => &[('[', ']')],
            Brackets(B::CurlyBracket) => &[('{', '}')],
            Brackets(B::AngleBracket) => &[('<', '>')],
            Quotes(Q::All) => &[('"', '"'), ('\'', '\''), ('\x60', '\x60')],
            Quotes(Q::DoubleQuote) => &[('"', '"')],
            Quotes(Q::SingleQuote) => &[('\'', '\'')],
            Quotes(Q::Tick) => &[('\x60', '\x60')],
            Pair { left, right } => &[(left, right)],
        };
        // Prefer the innermost surrounding pair, then the nearest following pair.
        let mut best = None;
        for &(left, right) in pairs {
            let mut openings = Vec::new();
            let mut escaped = false;
            for (at, c) in self.text.char_indices() {
                if left == right && (escaped || c == '\\') {
                    escaped = !escaped;
                    continue;
                }
                if c == left && (left != right || openings.is_empty()) {
                    openings.push(at);
                } else if c == right {
                    let Some(open) = openings.pop() else { continue };
                    if at < self.view.cursor || (open > self.view.cursor && !object.check_next) {
                        continue;
                    }
                    let rank = (open > self.view.cursor, open.abs_diff(self.view.cursor));
                    if best.as_ref().is_none_or(|(key, _)| rank < *key) {
                        let range = if around {
                            open..at + c.len_utf8()
                        } else {
                            open + left.len_utf8()..at
                        };
                        best = Some((rank, self.boundary(range.start)..self.boundary(range.end)));
                    }
                }
            }
        }
        best.map(|(_, range)| range)
    }
}
