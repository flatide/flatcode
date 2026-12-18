// Editing needs byte spans even when the source is incomplete. Keep the skipped
// comments and whitespace alongside the tokens of the ProperTee grammar.
pub(super) const KEYWORDS: &[&str] = &[
    "if",
    "then",
    "elseif",
    "else",
    "end",
    "loop",
    "in",
    "do",
    "break",
    "continue",
    "function",
    "thread",
    "return",
    "not",
    "and",
    "or",
    "true",
    "false",
    "null",
    "infinite",
    "limit",
    "multi",
    "monitor",
    "debug",
    "import",
    "as",
    "onerror",
    "onstop",
    "otherwise",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PieceKind {
    Whitespace,
    Semicolon,
    LineComment,
    BlockComment,
    Keyword,
    Identifier,
    Integer,
    String,
    Symbol,
    Invalid,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Piece {
    pub kind: PieceKind,
    pub start: usize,
    pub end: usize,
}

impl Piece {
    pub fn text(self, source: &str) -> &str {
        &source[self.start..self.end]
    }
}

// Use the bundled engine's byte spans for formatting, navigation and hover,
// including code after an invalid character in a partially typed expression.
// The runtime skips semicolons with whitespace. Keep each one for formatting.
pub(super) fn pieces(source: &str) -> impl Iterator<Item = Piece> + '_ {
    use propertee_core::parser::{pieces, PieceKind as Core};
    let mut tokens = pieces(source).into_iter();
    let mut spaces = 0..0;
    std::iter::from_fn(move || loop {
        if !spaces.is_empty() {
            let start = spaces.start;
            let kind = if source.as_bytes()[start] == b';' {
                spaces.start += 1;
                PieceKind::Semicolon
            } else {
                spaces.start = source[spaces.clone()]
                    .find(';')
                    .map_or(spaces.end, |n| start + n);
                PieceKind::Whitespace
            };
            return Some(Piece {
                kind,
                start,
                end: spaces.start,
            });
        }
        let p = tokens.next()?;
        let kind = match p.kind {
            Core::Whitespace => {
                spaces = p.start..p.end;
                continue;
            }
            Core::LineComment => PieceKind::LineComment,
            Core::BlockComment => PieceKind::BlockComment,
            Core::Keyword => PieceKind::Keyword,
            Core::Identifier => PieceKind::Identifier,
            Core::Integer => PieceKind::Integer,
            Core::String => PieceKind::String,
            Core::Symbol => PieceKind::Symbol,
            _ => PieceKind::Invalid,
        };
        return Some(Piece {
            kind,
            start: p.start,
            end: p.end,
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_cover_the_source_and_recover_after_an_unrecognized_character() {
        use PieceKind::*;
        let source = "if iffy::f(1..2);\t\"한\\\"글\" != null\r\n//end\n@bad";
        let tokens: Vec<_> = pieces(source).collect();
        assert_eq!(
            tokens
                .iter()
                .map(|p| p.text(source))
                .collect::<std::string::String>(),
            source
        );
        assert_eq!(
            tokens
                .iter()
                .filter(|p| p.kind != Whitespace)
                .map(|p| (p.kind, p.text(source)))
                .collect::<Vec<_>>(),
            [
                (Keyword, "if"),
                (Identifier, "iffy"),
                (Symbol, "::"),
                (Identifier, "f"),
                (Symbol, "("),
                (Integer, "1"),
                (Symbol, ".."),
                (Integer, "2"),
                (Symbol, ")"),
                (Semicolon, ";"),
                (String, "\"한\\\"글\""),
                (Symbol, "!="),
                (Keyword, "null"),
                (LineComment, "//end"),
                (Invalid, "@"),
                (Identifier, "bad")
            ],
        );
    }
}
