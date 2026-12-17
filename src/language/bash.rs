//! Highlight Bash and complete local names without expanding or executing shell input.
use super::{Color, Completion, Piece, PieceKind, Token};
use PieceKind::*;

const KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "case", "esac", "for", "select", "while", "until", "do",
    "done", "in", "function", "time", "coproc",
];
const BUILTINS: &[&str] = &[
    "alias",
    "bg",
    "bind",
    "break",
    "builtin",
    "caller",
    "cd",
    "command",
    "compgen",
    "complete",
    "compopt",
    "continue",
    "declare",
    "dirs",
    "disown",
    "echo",
    "enable",
    "eval",
    "exec",
    "exit",
    "export",
    "false",
    "fc",
    "fg",
    "getopts",
    "hash",
    "help",
    "history",
    "jobs",
    "kill",
    "let",
    "local",
    "logout",
    "mapfile",
    "popd",
    "printf",
    "pushd",
    "pwd",
    "read",
    "readarray",
    "readonly",
    "return",
    "set",
    "shift",
    "shopt",
    "source",
    "suspend",
    "test",
    "times",
    "trap",
    "true",
    "type",
    "typeset",
    "ulimit",
    "umask",
    "unalias",
    "unset",
    "wait",
];

const BREAKS: &str = "'\"`\\$()[]{};|&<>=";

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

// Include the sigil and any parameter operators, including nested defaults.
// Keep $(...) and $((...)) as separate symbols for bracket matching.
fn variable_len(text: &str) -> usize {
    let Some(tail) = text.strip_prefix('$') else {
        return 0;
    };
    if tail.starts_with('{') {
        let mut depth = 0;
        for (i, c) in tail.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 2;
                    }
                }
                '\n' | '\r' | '"' | '\'' | '`' => return i + 1,
                _ => {}
            }
        }
        text.len()
    } else if tail.starts_with(|c: char| c.is_ascii_digit() || "@*#?-$!".contains(c)) {
        2
    } else if tail.starts_with(['(', '\'', '"']) {
        0
    } else {
        text.len() - tail.trim_start_matches(name_char).len()
    }
}

fn heredoc(rest: &str) -> Option<(&str, bool)> {
    let strip = rest.starts_with('-');
    let text = rest[usize::from(strip)..].trim_start_matches([' ', '\t']);
    let tag = match text.chars().next()? {
        c @ ('"' | '\'') => text[1..].split(['\r', '\n']).next()?.split_once(c)?.0,
        _ => text
            .strip_prefix('\\')
            .unwrap_or(text)
            .split(|c: char| c.is_whitespace() || ";|&<>()".contains(c))
            .next()?,
    };
    (!tag.is_empty()).then_some((tag, strip))
}

pub(super) fn tokens(source: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut at = 0;
    let mut quote = None;
    let mut boundary = true;
    let mut parens = 0usize;
    let mut documents = Vec::new();
    while at < source.len() {
        let start = at;
        let rest = &source[start..];
        let first = rest.chars().next().unwrap();
        let length = if quote == Some('\'') {
            0
        } else {
            variable_len(rest)
        };
        let (kind, color) = if length > 0 {
            at += length;
            (Identifier, Color::Blue)
        } else if quote.is_some() || matches!(first, '\'' | '"' | '`') {
            let delimiter = quote.unwrap_or(first);
            let escapes = delimiter != '\'' || source[..start].ends_with('$');
            if quote.is_none() {
                at += 1;
            }
            quote = Some(delimiter);
            let mut chars = source[at..].chars();
            while let Some(c) = chars.next() {
                if c == '$' && delimiter != '\'' && variable_len(&source[at..]) > 0 {
                    break;
                }
                at += c.len_utf8();
                if c == delimiter {
                    quote = None;
                    break;
                }
                if c == '\\' && escapes {
                    at += chars.next().map_or(0, char::len_utf8);
                }
            }
            (String, Color::Green)
        } else if first == '#' && boundary {
            at += rest.find(['\r', '\n']).unwrap_or(rest.len());
            (LineComment, Color::DarkGrey)
        } else if first == '\\' {
            at += 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
            (String, Color::Reset)
        } else if let Some(after) = rest.strip_prefix("<<") {
            if after.starts_with('<') {
                at += 3;
            } else {
                at += 2;
                if parens == 0 {
                    documents.extend(heredoc(after));
                }
            }
            (Symbol, Color::Reset)
        } else if matches!(first, '\r' | '\n') && !documents.is_empty() {
            // The bodies follow the command line, in redirection order. Ignore
            // brackets, quotes and comment markers until each closing delimiter.
            at += 1 + usize::from(rest.starts_with("\r\n"));
            for (tag, strip) in documents.drain(..) {
                for line in source[at..].split_inclusive('\n') {
                    at += line.len();
                    let line = line.trim_end_matches(['\r', '\n']);
                    if line == tag || (strip && line.trim_start_matches('\t') == tag) {
                        break;
                    }
                }
            }
            (String, Color::Green)
        } else if first.is_whitespace() {
            at += if documents.is_empty() {
                rest.len() - rest.trim_start().len()
            } else {
                first.len_utf8()
            };
            (Whitespace, Color::Reset)
        } else if BREAKS.contains(first) {
            if first == '(' {
                parens += 1;
            }
            if first == ')' {
                parens = parens.saturating_sub(1);
            }
            at += 1;
            (Symbol, Color::Reset)
        } else {
            at += rest
                .find(|c: char| c.is_whitespace() || BREAKS.contains(c))
                .unwrap_or(rest.len());
            let word = &source[start..at];
            if KEYWORDS.contains(&word) {
                (Keyword, Color::Magenta)
            } else if BUILTINS.contains(&word) {
                (Identifier, Color::Cyan)
            } else if word.bytes().all(|b| b.is_ascii_digit()) {
                (Integer, Color::Yellow)
            } else {
                (Identifier, Color::Reset)
            }
        };
        boundary = kind == Whitespace
            || (kind == Symbol && ";|&<>()".contains(first))
            || rest[..at - start].ends_with(['\n', '\r']);
        tokens.push(Token {
            piece: Piece {
                kind,
                start,
                end: at,
            },
            color,
        });
    }
    tokens
}

pub(super) fn complete(tokens: &[Token], source: &str, cursor: usize) -> Option<Completion> {
    let index = tokens.partition_point(|t| t.piece.end < cursor);
    let piece = tokens.get(index)?.piece;
    if cursor <= piece.start || !matches!(piece.kind, Identifier | Keyword) {
        return None;
    }
    let prefix = &source[piece.start..cursor];
    let mut choices = Vec::new();
    let mut range = piece.start..piece.end;
    if prefix.starts_with('$') {
        let mut close = false;
        if let Some(inner) = piece.text(source).strip_prefix("${") {
            // Keep the operator and default value if completing a name in ${x:-value}.
            let suffix = inner.trim_start_matches(name_char);
            close = suffix.is_empty() || suffix == "}";
            if !close {
                range.end -= suffix.len();
            }
        }
        let mut declaration = false;
        for t in tokens {
            let word = t.piece.text(source);
            if t.piece.kind == Whitespace {
                declaration &= !word.contains(['\r', '\n']);
                continue;
            }
            if declaration && word.starts_with('-') {
                continue;
            }
            let tail = &source[t.piece.end..];
            let assign = tail.starts_with('=') && !tail.starts_with("==");
            let name = word.strip_suffix('+').unwrap_or(word);
            if (declaration || assign)
                && !name.is_empty()
                && name.chars().all(name_char)
                && !name.as_bytes()[0].is_ascii_digit()
            {
                let sigil = if prefix.starts_with("${") { "${" } else { "$" };
                let end = if close { "}" } else { "" };
                choices.push(format!("{sigil}{name}{end}"));
            }
            declaration = matches!(
                word,
                "declare" | "local" | "readonly" | "typeset" | "export" | "read" | "for" | "select"
            );
        }
    } else {
        choices.extend(KEYWORDS.iter().chain(BUILTINS).map(|s| (*s).to_owned()));
    }
    choices.retain(|s| s.starts_with(prefix) && s != &source[range.clone()]);
    choices.sort_unstable();
    choices.dedup();
    (!choices.is_empty()).then_some(Completion {
        range,
        choices,
        selected: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(source: &str) -> Vec<Token> {
        let spans = tokens(source);
        let mut end = 0;
        for t in &spans {
            assert_eq!(end, t.piece.start);
            end = t.piece.end;
            assert!(end > t.piece.start && source.is_char_boundary(end));
        }
        assert_eq!(end, source.len());
        spans
    }

    #[test]
    fn distinguishes_hash_in_words_quotes_and_expansions_from_comments() {
        use Color::*;
        let source = concat!("#!/usr/bin/env bash\nif [[ $# -gt 0 ]]; then\r\n",
            "  printf '한글 $x # (' \"text\n$name ${HOME:-${tmp}}\" abc#1 \\# $1 $? $$ $@ # 설명\nfi");
        let tokens = checked(source);
        let colors: Vec<_> = tokens
            .iter()
            .map(|t| (t.piece.text(source), t.color))
            .collect();
        for expected in [
            ("#!/usr/bin/env bash", DarkGrey),
            ("if", Magenta),
            ("$#", Blue),
            ("0", Yellow),
            ("printf", Cyan),
            ("'한글 $x # ('", Green),
            ("\"text\n", Green),
            ("$name", Blue),
            ("${HOME:-${tmp}}", Blue),
            ("abc#1", Reset),
            ("\\#", Reset),
            ("$1", Blue),
            ("$?", Blue),
            ("$$", Blue),
            ("$@", Blue),
            ("# 설명", DarkGrey),
        ] {
            assert!(colors.contains(&expected), "missing {expected:?}");
        }
    }

    #[test]
    fn heredocs_ignore_brackets_but_shifts_and_here_strings_keep_following_code() {
        let source = "cat <<-'END'\n\t# ( '\n\tEND\necho $((1 << 2))\ncat <<< '$x'\nexit";
        let tokens = checked(source);
        let symbols: std::string::String = tokens
            .iter()
            .filter(|t| t.piece.kind == Symbol)
            .map(|t| t.piece.text(source))
            .filter(|s| matches!(*s, "(" | ")"))
            .collect();
        assert_eq!(symbols, "(())");
        assert_eq!(tokens.last().unwrap().color, Color::Cyan);
        for partial in [
            "echo \"한글 $name",
            "echo ${name",
            "cat <<END\n한글(",
            "echo \\",
            "'unterminated",
        ] {
            checked(partial);
        }
    }

    #[test]
    fn completion_uses_local_declarations_and_keeps_parameter_defaults() {
        let source = "local -r local_name\nexport APP_NAME=한글\n# APP_NONE=hidden\nAPP_PATH=x\necho \"${APP:-default}\"";
        let spans = checked(source);
        let c = complete(&spans, source, source.find(":-").unwrap()).unwrap();
        assert_eq!(c.choices, ["${APP_NAME", "${APP_PATH"]);
        assert_eq!(&source[c.range], "${APP");
        for (tail, expected) in [
            ("pri", "printf"),
            ("whi", "while"),
            ("$loc", "$local_name"),
            ("${APP_N", "${APP_NAME}"),
        ] {
            let text = format!("{source}\n{tail}");
            let c = complete(&checked(&text), &text, text.len()).unwrap();
            assert_eq!(c.choices, [expected]);
        }
    }
}
