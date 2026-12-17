//! Color csh and tcsh scripts without running the shell or expanding words.
use super::{Color, Piece, PieceKind, Token};
use PieceKind::*;

const KEYWORDS: &[&str] = &[
    "if", "then", "else", "endif", "foreach", "while", "end", "switch", "case", "default",
    "breaksw", "endsw", "break", "continue", "repeat", "goto", "exit", "onintr",
];
const BUILTINS: &[&str] = &[
    "@",
    "alias",
    "alloc",
    "bg",
    "bindkey",
    "builtins",
    "bye",
    "cd",
    "chdir",
    "complete",
    "dirs",
    "echo",
    "echotc",
    "eval",
    "exec",
    "fg",
    "filetest",
    "glob",
    "hashstat",
    "history",
    "hup",
    "jobs",
    "kill",
    "limit",
    "login",
    "logout",
    "ls-F",
    "nice",
    "nohup",
    "notify",
    "popd",
    "printenv",
    "pushd",
    "rehash",
    "sched",
    "set",
    "setenv",
    "settc",
    "setty",
    "shift",
    "source",
    "stop",
    "suspend",
    "telltc",
    "termname",
    "time",
    "umask",
    "unalias",
    "uncomplete",
    "unhash",
    "unlimit",
    "unset",
    "unsetenv",
    "wait",
    "watchlog",
    "where",
    "which",
];

fn word(text: &str) -> (PieceKind, Color) {
    if KEYWORDS.contains(&text) {
        (Keyword, Color::Magenta)
    } else if BUILTINS.contains(&text) {
        (Identifier, Color::Cyan)
    } else if text.bytes().all(|b| b.is_ascii_digit()) {
        (Integer, Color::Yellow)
    } else {
        (Identifier, Color::Reset)
    }
}

pub(super) fn complete(tokens: &[Token], source: &str, cursor: usize) -> Option<super::Completion> {
    let idx = tokens.partition_point(|t| t.piece.end < cursor);
    let piece = tokens.get(idx)?.piece;
    if cursor <= piece.start || !matches!(piece.kind, Keyword | Identifier) {
        return None;
    }
    let prefix = &source[piece.start..cursor];
    let mut choices = Vec::new();
    if prefix.starts_with('$') {
        // Only offer names declared in this file. Never read the user's environment.
        let mut words = tokens
            .iter()
            .filter(|t| t.piece.kind != Whitespace)
            .peekable();
        while let Some(t) = words.next() {
            if matches!(t.piece.text(source), "set" | "setenv" | "foreach" | "@") {
                if let Some(next) = words.peek() {
                    let name = next.piece.text(source);
                    if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                        choices.push(format!("${name}"));
                    }
                }
            }
        }
    } else {
        choices.extend(KEYWORDS.iter().chain(BUILTINS).map(|s| (*s).to_owned()));
    }
    choices.retain(|s| s.starts_with(prefix) && s != piece.text(source));
    choices.sort_unstable();
    choices.dedup();
    (!choices.is_empty()).then_some(super::Completion {
        range: piece.start..piece.end,
        choices,
        selected: 0,
    })
}

// Count the sigil too, so the '#' in $#argv never opens a comment.
fn variable_len(text: &str) -> usize {
    let tail = &text[1..];
    if tail.starts_with(['$', '*', '<', '!']) {
        return 2;
    }
    let braced = tail.starts_with('{');
    let mut end = 1 + usize::from(braced);
    if text[end..].starts_with(['#', '?', '%']) {
        end += 1;
    }
    let name = end;
    while text
        .as_bytes()
        .get(end)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        end += 1;
    }
    if end == name || (braced && !text[end..].starts_with('}')) {
        return 0;
    }
    end + usize::from(braced)
}

pub(crate) fn tokens(source: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut at = 0;
    let mut quote = None;
    while at < source.len() {
        let start = at;
        let rest = &source[at..];
        let first = rest.chars().next().unwrap();
        let variable = if first == '$' && quote != Some('\'') {
            variable_len(rest)
        } else {
            0
        };
        let (kind, color) = if variable > 0 {
            at += variable;
            (Identifier, Color::Blue)
        } else if quote.is_some() || matches!(first, '\'' | '"' | '`') {
            // Split interpolated strings around variables, preserving both quotes.
            // Recover at a line break if the closing quote hasn't been typed yet.
            let closing = quote.unwrap_or(first);
            if quote.is_none() {
                at += 1;
            }
            quote = Some(closing);
            let mut chars = source[at..].chars();
            while let Some(ch) = chars.next() {
                if matches!(ch, '\n' | '\r') {
                    quote = None;
                    break;
                }
                if ch == '$' && closing != '\'' && variable_len(&source[at..]) > 0 {
                    break;
                }
                at += ch.len_utf8();
                if ch == closing {
                    quote = None;
                    break;
                }
                if ch == '\\' {
                    at += chars.next().map_or(0, char::len_utf8);
                }
            }
            (String, Color::Green)
        } else if first == '#' {
            at += rest.find(['\r', '\n']).unwrap_or(rest.len());
            (LineComment, Color::DarkGrey)
        } else if first == '\\' {
            at += 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
            (String, Color::Reset)
        } else if first.is_whitespace() {
            at += rest.len() - rest.trim_start().len();
            (Whitespace, Color::Reset)
        } else {
            let len = rest
                .find(|ch: char| ch.is_whitespace() || "'\"`\\#$()[]{};|&<>=!:".contains(ch))
                .unwrap_or(rest.len());
            if len > 0 {
                at += len;
                word(&rest[..len])
            } else {
                at += first.len_utf8();
                (Symbol, Color::Reset)
            }
        };
        if at > start {
            tokens.push(Token {
                piece: Piece {
                    kind,
                    start,
                    end: at,
                },
                color,
            });
        }
    }
    tokens
}
