mod format;
mod lexer;

use crate::buffer::Buffer;
use crossterm::style::Color;
use lexer::{pieces, Piece, PieceKind, KEYWORDS};
use propertee_core::builtin::Builtins;
use propertee_core::interp::INTERPRETER_DISPATCHED_NAMES;
use propertee_core::parser;
use std::borrow::Cow;
use std::ops::Range;

fn lone_returns(text: &str) -> impl Iterator<Item = usize> + '_ {
    text.match_indices('\r')
        .map(|(i, _)| i)
        .filter(|&i| text.as_bytes().get(i + 1) != Some(&b'\n'))
}

// The editor treats a lone CR as a line ending. The engine counts only LF.
// Adjust trivia so each token begins at its editor line and character column.
pub fn script_source(source: &str) -> Cow<'_, str> {
    if lone_returns(source).next().is_none() {
        return Cow::Borrowed(source);
    }
    let mut snapshot = String::with_capacity(source.len());
    for piece in pieces(source) {
        let part = piece.text(source);
        if matches!(piece.kind, PieceKind::Whitespace | PieceKind::BlockComment) {
            let mut start = 0;
            for i in lone_returns(part) {
                snapshot.push_str(&part[start..i]);
                snapshot.push('\n');
                start = i + 1;
            }
            snapshot.push_str(&part[start..]);
        } else {
            snapshot.push_str(part);
            if piece.kind == PieceKind::String {
                let missing = lone_returns(part).count();
                if missing > 0 {
                    // Keep the literal byte-for-byte, then realign the next token.
                    snapshot.extend(std::iter::repeat_n('\n', missing));
                    let tail = part.rsplit(['\r', '\n']).next().unwrap_or_default();
                    snapshot.extend(std::iter::repeat_n(' ', tail.chars().count()));
                }
            }
        }
    }
    Cow::Owned(snapshot)
}

pub struct Diagnostic {
    pub line: i32,
    pub col: i32,
    pub message: String,
}

pub fn check_syntax(source: &str) -> Result<(), Diagnostic> {
    let program = parser::parse(&script_source(source), "<memory>").map_err(|e| Diagnostic {
        line: e.line,
        col: e.col,
        message: e.message,
    })?;
    if let Some(e) = parser::load_checks::first_violation(&program) {
        return Err(Diagnostic {
            line: e.line,
            col: e.col,
            message: format!("load error at {}:{} - {}", e.line, e.column(), e.message),
        });
    }
    Ok(())
}

pub struct Token {
    pub piece: Piece,
    pub color: Color,
}

pub struct Syntax {
    builtins: Vec<String>,
    pub tokens: Vec<Token>,
}

pub struct Completion {
    pub range: Range<usize>,
    pub choices: Vec<String>,
    pub selected: usize,
}

impl Syntax {
    pub fn new(source: &str) -> Self {
        let mut builtins = Builtins::standard(Default::default()).names();
        builtins.extend(INTERPRETER_DISPATCHED_NAMES.map(str::to_owned));
        builtins.sort_unstable();
        let mut syntax = Self {
            builtins,
            tokens: Vec::new(),
        };
        syntax.refresh(source);
        syntax
    }

    pub fn refresh(&mut self, source: &str) {
        let mut pieces: Vec<_> = pieces(source).collect();
        // The runtime reads an unfinished block comment as adjacent '/' and '*' tokens.
        // During editing it should already have comment color and suppress completions.
        if let Some(i) = pieces.windows(2).position(|pair| {
            pair[0].end == pair[1].start
                && pair[0].text(source) == "/"
                && pair[1].text(source) == "*"
        }) {
            pieces.truncate(i + 1);
            pieces[i].kind = PieceKind::BlockComment;
            pieces[i].end = source.len();
        }
        self.tokens = pieces
            .into_iter()
            .map(|piece| {
                let text = piece.text(source);
                let color = match piece.kind {
                    PieceKind::Keyword if matches!(text, "true" | "false" | "null") => {
                        Color::Yellow
                    }
                    PieceKind::Keyword => Color::Magenta,
                    PieceKind::Identifier
                        if self
                            .builtins
                            .binary_search_by(|b| b.as_str().cmp(text))
                            .is_ok() =>
                    {
                        Color::Cyan
                    }
                    PieceKind::Integer => Color::Yellow,
                    PieceKind::String => Color::Green,
                    PieceKind::LineComment | PieceKind::BlockComment => Color::DarkGrey,
                    PieceKind::Invalid if text.starts_with('"') => Color::Green,
                    PieceKind::Invalid => Color::Red,
                    _ => Color::Reset,
                };
                Token { piece, color }
            })
            .collect();
    }

    pub fn complete(&self, source: &str, cursor: usize) -> Option<Completion> {
        let index = self.tokens.partition_point(|t| t.piece.end < cursor);
        let word = &self.tokens.get(index)?.piece;
        if cursor <= word.start || !matches!(word.kind, PieceKind::Identifier | PieceKind::Keyword)
        {
            return None;
        }
        let prefix = &source[word.start..cursor];
        let names = self
            .tokens
            .iter()
            .filter(|t| t.piece.kind == PieceKind::Identifier && t.piece.start != word.start)
            .map(|t| t.piece.text(source));
        let mut choices: Vec<_> = KEYWORDS
            .iter()
            .copied()
            .chain(self.builtins.iter().map(String::as_str))
            .chain(names)
            .filter(|name| name.starts_with(prefix))
            .collect();
        choices.sort_unstable();
        choices.dedup();
        Some(Completion {
            range: word.start..word.end,
            choices: choices.into_iter().map(str::to_owned).collect(),
            selected: 0,
        })
    }
}

pub fn insert_newline(buffer: &mut Buffer) {
    let mut range = buffer.edit_range();
    let source = buffer.text();
    let before = &source[..range.start];
    let indent = format::indentation(before);
    let mut value = String::new();
    let row = buffer.row_at(range.start);
    if range.is_empty() && range.start == buffer.end(row) {
        let line = buffer.line(row);
        let trimmed = line.trim_start_matches([' ', '\t']);
        let first = pieces(trimmed).next().map(|p| p.text(trimmed));
        if matches!(
            first,
            Some("end" | "else" | "elseif" | "monitor" | ")" | "]" | "}")
        ) {
            if let Some(width) = indent.last {
                value.push_str(&" ".repeat(width));
                value.push_str(trimmed);
                range.start = buffer.start(row);
            }
        }
    }
    value.push_str(buffer.newline());
    value.push_str(&" ".repeat(indent.next));
    let cursor = range.start + value.len();
    buffer.replace(range, &value, cursor);
}

pub fn format_buffer(buffer: &mut Buffer) -> Result<bool, String> {
    let source = buffer.text();
    let formatted = format::format(source).map_err(|e| match e {
        format::FormatError::Lex { at } => {
            let row = buffer.row_at(at);
            let col = crate::buffer::display_width(&source[buffer.start(row)..at]);
            format!(
                "Format stopped at line {}, column {}. Check the token or its closing delimiter.",
                row + 1,
                col + 1
            )
        }
        format::FormatError::Changed => {
            "Format stopped because it would change the script’s tokens.".into()
        }
    })?;
    if formatted == source {
        return Ok(false);
    }
    // The formatter preserves the tokens. Keep the caret before the same non-space character.
    let count = source[..buffer.cursor()]
        .chars()
        .filter(|c| !c.is_whitespace())
        .count();
    let cursor = formatted
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace())
        .nth(count)
        .map_or(formatted.len(), |(at, _)| at);
    buffer.replace(0..source.len(), &formatted, cursor);
    Ok(true)
}
