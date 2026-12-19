use super::lexer::{pieces, Piece, PieceKind};
use crate::buffer::TAB_STOP;

#[derive(Debug)]
pub(super) enum FormatError {
    Lex { at: usize },
    Changed,
}

fn is_code(piece: &Piece) -> bool {
    !matches!(
        piece.kind,
        PieceKind::Whitespace
            | PieceKind::Semicolon
            | PieceKind::LineComment
            | PieceKind::BlockComment
    )
}

// Split only on line endings in whitespace. Newlines inside a string or a
// block comment belong to that token and must survive formatting verbatim.
fn visit_lines(source: &str, mut visit: impl FnMut(usize, &[Piece])) -> Result<(), FormatError> {
    let mut line = Vec::new();
    let mut preceding_breaks = 0;
    for piece in pieces(source) {
        match piece.kind {
            PieceKind::Invalid => return Err(FormatError::Lex { at: piece.start }),
            PieceKind::Whitespace => {
                let s = piece.text(source);
                let breaks =
                    s.bytes().filter(|&b| b == b'\n').count() + super::lone_returns(s).count();
                if breaks > 0 {
                    visit(preceding_breaks, &line);
                    line.clear();
                    preceding_breaks = breaks;
                }
            }
            _ => line.push(piece),
        }
    }
    visit(preceding_breaks, &line);
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    Block,
    Delimiter,
}

fn continues(text: &str) -> bool {
    matches!(text, "=" | "+" | "-" | "*" | "/" | "%")
        || matches!(text, ">" | "<" | "==" | "!=" | ">=" | "<=")
        || matches!(text, "." | ".." | "::" | "$" | ":")
        || matches!(
            text,
            "and" | "or" | "not" | "in" | "if" | "elseif" | "limit" | "otherwise"
        )
}

#[derive(Default)]
struct Layout {
    // Open constructs on the same line share its indentation.
    frames: Vec<(FrameKind, usize)>,
    previous_code: Option<Piece>,
}

impl Layout {
    fn closing_frame(&self, token: &str) -> Option<usize> {
        match token {
            "end" | "else" | "elseif" | "monitor" => self
                .frames
                .iter()
                .rposition(|(kind, _)| *kind == FrameKind::Block),
            ")" | "]" | "}" => self
                .frames
                .len()
                .checked_sub(1)
                .filter(|&i| self.frames[i].0 == FrameKind::Delimiter),
            _ => None,
        }
    }

    fn base(&self) -> usize {
        self.frames.last().map_or(0, |&(_, width)| width + TAB_STOP)
    }

    fn next(&self, source: &str) -> usize {
        if self
            .previous_code
            .is_some_and(|p| continues(p.text(source)))
        {
            self.base() + TAB_STOP
        } else {
            self.base()
        }
    }

    fn line(&mut self, source: &str, tokens: &[Piece]) -> usize {
        let mut code = tokens.iter().filter(|p| is_code(p)).peekable();
        let Some(first) = code.peek() else {
            return self.base();
        };
        let matching = self
            .closing_frame(first.text(source))
            .map(|i| self.frames[i].1);
        let structural = matching.unwrap_or_else(|| self.base());
        let width = matching.unwrap_or_else(|| self.next(source));
        for &piece in code {
            let token = piece.text(source);
            if let Some(i) = self.closing_frame(token) {
                self.frames.truncate(i);
            }
            match token {
                "then" | "do" | "else" | "monitor" => {
                    self.frames.push((FrameKind::Block, structural))
                }
                "(" | "[" | "{" => self.frames.push((FrameKind::Delimiter, width)),
                _ => {}
            }
            self.previous_code = Some(piece);
        }
        width
    }
}

#[derive(Default)]
pub(super) struct Indentation {
    pub last: Option<usize>,
    pub next: usize,
}

pub(super) fn indentation(source: &str) -> Indentation {
    let mut layout = Layout::default();
    let mut last = None;
    let result = visit_lines(source, |_, tokens| {
        let width = layout.line(source, tokens);
        last = (!tokens.is_empty()
            && !tokens.iter().any(|p| p.text(source).contains(['\r', '\n'])))
        .then_some(width);
    });
    if result.is_err() {
        return Indentation::default();
    }
    Indentation {
        last,
        next: layout.next(source),
    }
}

fn ends_operand(piece: Piece, source: &str) -> bool {
    matches!(
        piece.kind,
        PieceKind::Identifier | PieceKind::Integer | PieceKind::String
    ) || matches!(
        piece.text(source),
        ")" | "]" | "}" | "true" | "false" | "null"
    )
}

fn needs_space(source: &str, previous: Piece, current: Piece, after_unary: bool) -> bool {
    let left = previous.text(source);
    let right = current.text(source);
    if previous.kind == PieceKind::BlockComment || current.kind == PieceKind::BlockComment {
        return true;
    }
    if current.kind == PieceKind::Semicolon {
        return false;
    }
    if previous.kind == PieceKind::Semicolon
        || (left == "," && matches!(right, ":" | "." | ".."))
        || (left.ends_with('.') && right.starts_with('.'))
        || (left.ends_with(':') && right.starts_with(':'))
        || (left == "thread" && right == ":")
    {
        return true;
    }
    !(after_unary
        || matches!(left, "(" | "[" | "{" | "." | ".." | "$" | "::")
        || matches!(right, ")" | "]" | "}" | "," | ":" | "." | "..")
        || (previous.kind == PieceKind::Identifier && matches!(right, "(" | "::")))
}

fn column(text: &str) -> usize {
    text.rsplit(['\r', '\n'])
        .next()
        .unwrap_or_default()
        .chars()
        .count()
}

fn comment_padding(source: &str, out: &str, previous: Piece, comment: Piece) -> usize {
    let alignment = column(&source[..comment.start]).saturating_sub(column(out));
    if alignment >= 2 {
        alignment
    } else {
        (comment.start - previous.end).max(2)
    }
}

fn token_text(piece: Piece, source: &str) -> &str {
    let text = piece.text(source);
    if piece.kind == PieceKind::LineComment {
        text.trim_end()
    } else {
        text
    }
}

pub(super) fn signature(source: &str) -> impl Iterator<Item = (bool, PieceKind, &str)> {
    // Joining or splitting a line can change the meaning of a return. Blank
    // lines at the edges or between statements may still be normalized.
    let mut previous_end = None;
    pieces(source).filter_map(move |p| {
        if p.kind == PieceKind::Whitespace {
            return None;
        }
        let new_line = previous_end.is_some_and(|end| source[end..p.start].contains(['\r', '\n']));
        previous_end = Some(p.end);
        Some((new_line, p.kind, token_text(p, source)))
    })
}

pub(crate) fn line_ending(source: &str) -> &str {
    source.find(['\r', '\n']).map_or("\n", |i| {
        if source[i..].starts_with("\r\n") {
            "\r\n"
        } else {
            &source[i..i + 1]
        }
    })
}

pub(super) fn json(source: &str) -> Result<String, String> {
    // Validate first, then copy the original tokens to preserve duplicate keys,
    // string escapes and the exact spelling of numbers, including exponents.
    propertee_core::value::json::parse(source).map_err(|err| format!("Format stopped. {err}"))?;
    let newline = line_ending(source);
    let mut out = String::with_capacity(source.len());
    let mut depth = 0;
    let mut previous = "";
    for (_, _, text) in signature(source) {
        let closing = matches!(text, "}" | "]");
        if closing {
            depth -= 1;
        }
        let new_line = match previous {
            "{" | "[" => !closing,
            "," => true,
            _ => closing,
        };
        if new_line {
            out.push_str(newline);
            out.extend(std::iter::repeat_n(' ', depth * TAB_STOP));
        } else if previous == ":" {
            out.push(' ');
        }
        out.push_str(text);
        if matches!(text, "{" | "[") {
            depth += 1;
        }
        previous = text;
    }
    if source.trim_end_matches([' ', '\t']).ends_with(['\r', '\n']) {
        out.push_str(newline);
    }
    Ok(out)
}

pub(super) fn format(source: &str) -> Result<String, FormatError> {
    let newline = line_ending(source);
    let mut out = String::with_capacity(source.len());
    let mut layout = Layout::default();
    let mut unclosed_comment = None;
    visit_lines(source, |breaks, tokens| {
        if !out.is_empty() && breaks > 0 {
            out.push_str(newline);
            if breaks > 1 && !tokens.is_empty() {
                out.push_str(newline);
            }
        }
        if tokens.is_empty() {
            return;
        }
        let mut previous_code = layout.previous_code;
        let width = layout.line(source, tokens);
        out.extend(std::iter::repeat_n(' ', width));
        let mut previous = None;
        let mut unary = false;
        for &piece in tokens {
            if piece.kind == PieceKind::Symbol && source[piece.start..].starts_with("/*") {
                unclosed_comment.get_or_insert(piece.start);
            }
            if let Some(prev) = previous {
                if piece.kind == PieceKind::LineComment {
                    let spaces = comment_padding(source, &out, prev, piece);
                    out.extend(std::iter::repeat_n(' ', spaces));
                } else if needs_space(source, prev, piece, unary) {
                    out.push(' ');
                }
            }
            let text = token_text(piece, source);
            out.push_str(text);
            unary = text == "-" && !previous_code.is_some_and(|p| ends_operand(p, source));
            if is_code(&piece) {
                previous_code = Some(piece);
            }
            previous = Some(piece);
        }
    })?;
    if let Some(at) = unclosed_comment {
        return Err(FormatError::Lex { at });
    }
    if !signature(source).eq(signature(&out)) {
        return Err(FormatError::Changed);
    }
    Ok(out)
}
