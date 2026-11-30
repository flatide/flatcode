use crate::buffer::Buffer;
use crossterm::style::Color;
use propertee_cli::{format, line_editor};
use propertee_core::parser::{self, Piece, PieceKind};
use std::ops::Range;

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
        let mut syntax = Self {
            builtins: line_editor::builtin_names(),
            tokens: Vec::new(),
        };
        syntax.refresh(source);
        syntax
    }

    pub fn refresh(&mut self, source: &str) {
        let mut pieces = parser::pieces(source);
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
        // An offline file has no REPL scope. Supply its other identifier tokens as local names.
        let names = self
            .tokens
            .iter()
            .filter(|t| t.piece.kind == PieceKind::Identifier && t.piece.start != word.start)
            .map(|t| t.piece.text(source).to_owned())
            .collect::<Vec<_>>();
        let choices = line_editor::completions(
            word.text(source),
            cursor - word.start,
            line_editor::Context::Repl,
            &self.builtins,
            &names,
        )
        .into_iter()
        .map(|s| s.value)
        .collect();
        Some(Completion {
            range: word.start..word.end,
            choices,
            selected: 0,
        })
    }
}

pub fn insert_newline(buffer: &mut Buffer) {
    let mut range = buffer.edit_range();
    let source = buffer.text();
    let before = &source[..range.start];
    let indent = format::next_line_indent(before).unwrap_or(0);
    let mut value = String::new();
    let row = buffer.row_at(range.start);
    if range.is_empty() && range.start == buffer.end(row) {
        let line = buffer.line(row);
        let trimmed = line.trim_start_matches([' ', '\t']);
        let first = parser::pieces(trimmed).first().map(|p| p.text(trimmed));
        if matches!(
            first,
            Some("end" | "else" | "elseif" | "monitor" | ")" | "]" | "}")
        ) {
            if let Some(width) = format::last_line_indent(before) {
                value.push_str(&" ".repeat(width));
                value.push_str(trimmed);
                range.start = buffer.start(row);
            }
        }
    }
    value.push_str(buffer.newline());
    value.push_str(&" ".repeat(indent));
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
