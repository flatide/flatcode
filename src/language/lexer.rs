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

fn quoted_length(text: &str) -> Option<usize> {
    let mut chars = text.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some(i + 1),
            '\\' => {
                chars.next();
            }
            _ => {}
        }
    }
    None
}

pub(super) fn pieces(source: &str) -> impl Iterator<Item = Piece> + '_ {
    use PieceKind::*;
    let mut at = 0;
    let mut no_block_end = false;
    std::iter::from_fn(move || {
        let rest = &source[at..];
        let first = *rest.as_bytes().first()?;
        let (kind, len) = match first {
            b' ' | b'\t' | b'\r' | b'\n' => (
                Whitespace,
                rest.bytes()
                    .take_while(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
                    .count(),
            ),
            b';' => (Semicolon, 1),
            b'/' if rest.starts_with("//") => {
                (LineComment, rest.find(['\r', '\n']).unwrap_or(rest.len()))
            }
            b'/' if !no_block_end && rest.starts_with("/*") => {
                if let Some(close) = rest[2..].find("*/") {
                    (BlockComment, close + 4)
                } else {
                    // The runtime reads an unclosed /* as two operators. The
                    // highlighter can still show the remainder as a comment.
                    no_block_end = true;
                    (Symbol, 1)
                }
            }
            b'"' => quoted_length(rest).map_or((Invalid, rest.len()), |n| (String, n)),
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let n = rest
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    .count();
                (
                    if KEYWORDS.contains(&&rest[..n]) {
                        Keyword
                    } else {
                        Identifier
                    },
                    n,
                )
            }
            b'0'..=b'9' => (Integer, rest.bytes().take_while(u8::is_ascii_digit).count()),
            _ if matches!(
                rest.as_bytes().get(..2),
                Some(b".." | b"::" | b"==" | b">=" | b"<=" | b"!=")
            ) =>
            {
                (Symbol, 2)
            }
            _ if b".=(),:-*/%+${}[]><".contains(&first) => (Symbol, 1),
            _ => (Invalid, rest.len()),
        };
        let start = at;
        at += len;
        Some(Piece {
            kind,
            start,
            end: at,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_cover_the_source_and_stop_at_the_first_unrecognized_character() {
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
                (Invalid, "@bad")
            ],
        );
    }
}
