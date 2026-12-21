mod bash;
mod format;
mod kind;
mod lexer;
pub mod lsp;
mod python;
mod signature;
mod symbols;
pub(crate) mod tcsh;

pub(crate) use format::line_ending;
pub use kind::Language;
pub(crate) use lexer::PieceKind;
pub use signature::Signature;

use crate::buffer::Buffer;
use crossterm::style::Color;
use lexer::{pieces, Piece, KEYWORDS};
use propertee_cli::file_module_resolver::FileModuleResolver;
use propertee_core::ast::{FunctionDef, Import, StmtKind};
use propertee_core::builtin::Builtins;
use propertee_core::interp::INTERPRETER_DISPATCHED_NAMES;
use propertee_core::module::{ModuleRequest, ModuleResolver, ModuleSource};
use propertee_core::parser;
use std::borrow::Cow;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

pub fn resolve_import(resolver: &FileModuleResolver, import: &Import) -> Option<ModuleSource> {
    let request = ModuleRequest {
        module_id: import.module_id(),
        version: import
            .version
            .as_ref()
            .map(|v| v.digits.parse())
            .transpose()
            .ok()?,
    };
    resolver.resolve(&request).ok().flatten()
}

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

pub enum Highlighting {
    ProperTee(Syntax),
    Bash(Vec<Token>),
    Tcsh(Vec<Token>),
    Python(Vec<Token>),
}

impl Highlighting {
    pub fn for_language(language: Language, source: &str) -> Option<Self> {
        match language {
            Language::ProperTee | Language::Json => Some(Self::ProperTee(Syntax::new(source))),
            Language::Bash => Some(Self::Bash(bash::tokens(source))),
            Language::Tcsh | Language::Csh => Some(Self::Tcsh(tcsh::tokens(source))),
            Language::Python => Some(Self::Python(python::tokens(source))),
            Language::Plain => None,
        }
    }

    pub fn refresh(&mut self, source: &str, previous: Option<&str>) {
        match self {
            Self::ProperTee(syntax) => syntax.refresh(source, previous),
            Self::Bash(tokens) => *tokens = bash::tokens(source),
            Self::Tcsh(tokens) => *tokens = tcsh::tokens(source),
            Self::Python(tokens) => *tokens = python::tokens(source),
        }
    }

    pub fn complete(&self, source: &str, cursor: usize, path: Option<&Path>) -> Option<Completion> {
        match self {
            Self::ProperTee(syntax) => syntax.complete(source, cursor, path),
            Self::Bash(tokens) => bash::complete(tokens, source, cursor),
            Self::Tcsh(tokens) => tcsh::complete(tokens, source, cursor),
            Self::Python(_) => None,
        }
    }

    pub fn tokens(&self) -> &[Token] {
        match self {
            Self::ProperTee(syntax) => &syntax.tokens,
            Self::Bash(tokens) | Self::Tcsh(tokens) | Self::Python(tokens) => tokens,
        }
    }
}

pub struct Syntax {
    builtins: Vec<String>,
    pub tokens: Vec<Token>,
    // Only tokens whose server color differs from the local lexer need restoring.
    local_colors: Vec<(usize, Color)>,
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
            local_colors: Vec::new(),
        };
        syntax.refresh(source, None);
        syntax
    }

    fn is_builtin(&self, name: &str) -> bool {
        self.builtins
            .binary_search_by(|b| b.as_str().cmp(name))
            .is_ok()
    }

    fn refresh(&mut self, source: &str, previous: Option<&str>) {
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
        let mut tokens: Vec<_> = pieces
            .into_iter()
            .map(|piece| {
                let text = piece.text(source);
                let color = match piece.kind {
                    PieceKind::Keyword if matches!(text, "true" | "false" | "null") => {
                        Color::Yellow
                    }
                    PieceKind::Keyword => Color::Magenta,
                    PieceKind::Identifier if self.is_builtin(text) => Color::Cyan,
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
        if let Some(old) = previous.filter(|_| !self.local_colors.is_empty()) {
            lsp::semantic::carry(self, old, &mut tokens, source);
        } else {
            self.local_colors.clear();
        }
        self.tokens = tokens;
    }

    fn code_tokens(&self, range: Range<usize>) -> impl DoubleEndedIterator<Item = Piece> + '_ {
        use PieceKind::*;
        self.tokens[range]
            .iter()
            .map(|t| t.piece)
            .filter(|p| !matches!(p.kind, Whitespace | LineComment | BlockComment))
    }

    // A bare ::name on the next line is a property, not a call on the preceding identifier.
    fn qualifier<'a>(&self, source: &'a str, before: usize) -> Option<&'a str> {
        let mut tokens = self.code_tokens(0..before).rev();
        let separator = tokens.next()?;
        if separator.text(source) != "::" {
            return None;
        }
        let alias = tokens.next()?;
        (alias.kind == PieceKind::Identifier
            && !source[alias.end..separator.start].contains(['\r', '\n']))
        .then(|| alias.text(source))
    }

    pub fn call_at<'a>(&self, source: &'a str, at: usize) -> Option<(&'a str, Option<&'a str>)> {
        let index = self.tokens.partition_point(|t| t.piece.end <= at);
        let id = self.tokens.get(index)?.piece;
        let next = self.code_tokens(index + 1..self.tokens.len()).next()?;
        if id.kind != PieceKind::Identifier || next.text(source) != "(" {
            return None;
        }
        let name = id.text(source);
        if let Some(alias) = self.qualifier(source, index) {
            return Some((name, Some(alias)));
        }
        let previous = self
            .code_tokens(0..index)
            .next_back()
            .map(|p| p.text(source));
        if self.is_builtin(name) || matches!(previous, Some("function" | "::")) {
            return None;
        }
        Some((name, None))
    }

    // A call can be incomplete, so use the same declaration header for navigation
    // and parameter hints without requiring the entire buffer to parse.
    fn function_header(
        &self,
        source: &str,
        name: &str,
    ) -> Option<(Piece, impl Iterator<Item = Piece> + '_)> {
        let mut tokens = self.code_tokens(0..self.tokens.len());
        while let Some(keyword) = tokens.next() {
            if keyword.text(source) != "function" {
                continue;
            }
            let id = tokens.next()?;
            if id.text(source) == name && tokens.next()?.text(source) == "(" {
                return Some((id, tokens));
            }
        }
        None
    }

    pub fn definition_range(&self, source: &str, name: &str) -> Option<Range<usize>> {
        let (id, _) = self.function_header(source, name)?;
        Some(id.start..id.end)
    }

    // The call itself may be unfinished. Parse only the matching import declaration.
    fn find_import(&self, source: &str, alias: &str) -> Option<Import> {
        let mut tokens = self
            .code_tokens(0..self.tokens.len())
            .filter(|p| p.kind != PieceKind::Semicolon);
        while let Some(start) = tokens.next() {
            if start.text(source) != "import" {
                break;
            }
            tokens.find(|p| p.text(source) == "as")?;
            let name = tokens.next()?;
            if name.text(source) == alias {
                let header = parser::parse(&source[start.start..name.end], "<memory>").ok()?;
                return header.imports.into_iter().find(|i| i.alias.name == alias);
            }
        }
        None
    }

    pub fn imported_module(&self, source: &str, path: &Path, alias: &str) -> Option<ModuleSource> {
        let import = self.find_import(source, alias)?;
        let resolver = FileModuleResolver::new(path.parent()?).ok()?;
        resolve_import(&resolver, &import)
    }

    fn module_functions(
        &self,
        source: &str,
        path: &Path,
        alias: &str,
    ) -> Option<impl Iterator<Item = Arc<FunctionDef>>> {
        let module = self.imported_module(source, path, alias)?;
        let program = parser::parse(&module.source, &module.source_id).ok()?;
        Some(
            program
                .stmts
                .into_iter()
                .filter_map(|stmt| match stmt.kind {
                    StmtKind::FunctionDef(f) => Some(f),
                    _ => None,
                }),
        )
    }

    pub(crate) fn completion_context<'a>(
        &self,
        source: &'a str,
        cursor: usize,
    ) -> Option<(Range<usize>, Option<&'a str>)> {
        let index = self.tokens.partition_point(|t| t.piece.end < cursor);
        let word = &self.tokens.get(index)?.piece;
        let is_name = |p: &Piece| matches!(p.kind, PieceKind::Identifier | PieceKind::Keyword);
        if cursor <= word.start {
            return None;
        }
        let (before, range) = if is_name(word) {
            (index, word.start..word.end)
        } else if word.text(source) == "::" && cursor == word.end {
            let end = self
                .tokens
                .get(index + 1)
                .filter(|t| is_name(&t.piece))
                .map_or(cursor, |t| t.piece.end);
            (index + 1, cursor..end)
        } else {
            return None;
        };
        Some((range, self.qualifier(source, before)))
    }

    pub fn complete(&self, source: &str, cursor: usize, path: Option<&Path>) -> Option<Completion> {
        let (range, alias) = self.completion_context(source, cursor)?;
        let prefix = &source[range.start..cursor];
        if let Some(alias) = alias {
            let mut choices: Vec<_> = path
                .and_then(|path| self.module_functions(source, path, alias))
                .into_iter()
                .flatten()
                .filter(|f| !f.name.name.starts_with('_') && f.name.name.starts_with(prefix))
                .map(|f| f.name.name.clone())
                .collect();
            choices.sort_unstable();
            choices.dedup();
            return Some(Completion {
                range,
                choices,
                selected: 0,
            });
        }
        if prefix.is_empty() {
            return None;
        }
        let names = self
            .tokens
            .iter()
            .filter(|t| t.piece.kind == PieceKind::Identifier && t.piece.start != range.start)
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
            range,
            choices: choices.into_iter().map(str::to_owned).collect(),
            selected: 0,
        })
    }
}

// The partner and the direction to search from this bracket.
fn bracket_partner(ch: u8) -> Option<(u8, bool)> {
    Some(match ch {
        b'(' => (b')', true),
        b'[' => (b']', true),
        b'{' => (b'}', true),
        b')' => (b'(', false),
        b']' => (b'[', false),
        b'}' => (b'{', false),
        _ => return None,
    })
}

fn scan_brackets(
    bytes: &[u8],
    positions: impl Iterator<Item = usize>,
    mut expected: u8,
    forward: bool,
) -> Option<usize> {
    let mut outer = Vec::new();
    for at in positions {
        let Some((partner, opening)) = bracket_partner(bytes[at]) else {
            continue;
        };
        // When walking backwards, closing brackets start nested pairs.
        if opening == forward {
            outer.push(expected);
            expected = partner;
        } else if bytes[at] != expected {
            return None;
        } else if let Some(previous) = outer.pop() {
            expected = previous;
        } else {
            return Some(at);
        }
    }
    None
}

pub fn matching_bracket(buffer: &Buffer, syntax: Option<&Highlighting>) -> Option<usize> {
    let bytes = buffer.text().as_bytes();
    let cursor = buffer.cursor();
    let (expected, forward) = bracket_partner(*bytes.get(cursor)?)?;
    if let Some(syntax) = syntax {
        // Walk standalone symbols, skipping entire strings and comments in one step.
        let tokens = syntax.tokens();
        let i = tokens.partition_point(|t| t.piece.end <= cursor);
        if tokens.get(i)?.piece.kind != PieceKind::Symbol {
            return None;
        }
        let symbol = |t: &Token| (t.piece.kind == PieceKind::Symbol).then_some(t.piece.start);
        if forward {
            scan_brackets(
                bytes,
                tokens[i + 1..].iter().filter_map(symbol),
                expected,
                forward,
            )
        } else {
            scan_brackets(
                bytes,
                tokens[..i].iter().rev().filter_map(symbol),
                expected,
                forward,
            )
        }
    } else if forward {
        scan_brackets(bytes, cursor + 1..bytes.len(), expected, forward)
    } else {
        scan_brackets(bytes, (0..cursor).rev(), expected, forward)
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

pub(crate) fn propertee_layout(buffer: &Buffer) -> Result<String, String> {
    let source = buffer.text();
    format::format(source).map_err(|e| match e {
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
    })
}

pub fn format_buffer(buffer: &mut Buffer) -> Result<bool, String> {
    let formatted = propertee_layout(buffer)?;
    Ok(apply_format(buffer, &formatted))
}

pub fn format_json_buffer(buffer: &mut Buffer) -> Result<bool, String> {
    let formatted = format::json(buffer.text())?;
    Ok(apply_format(buffer, &formatted))
}

pub(crate) fn apply_propertee_format(buffer: &mut Buffer, formatted: &str) -> Result<bool, String> {
    if !format::signature(buffer.text()).eq(format::signature(formatted)) {
        return Err("Format stopped because it would change the script’s tokens.".into());
    }
    Ok(apply_format(buffer, formatted))
}

pub(crate) fn apply_format(buffer: &mut Buffer, formatted: &str) -> bool {
    let source = buffer.text();
    if formatted == source {
        return false;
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
    buffer.replace(0..source.len(), formatted, cursor);
    true
}
