//! Lex the editable buffer locally, including incomplete Python statements.
use super::{Color, Piece, PieceKind, Token};
use PieceKind::*;

fn word(text: &str) -> (PieceKind, Color) {
    match text {
        "True" | "False" | "None" => (Keyword, Color::Yellow),
        "and" | "as" | "assert" | "async" | "await" | "break" | "case" | "class" | "continue"
        | "def" | "del" | "elif" | "else" | "except" | "finally" | "for" | "from" | "global"
        | "if" | "import" | "in" | "is" | "lambda" | "match" | "nonlocal" | "not" | "or"
        | "pass" | "raise" | "return" | "try" | "while" | "with" | "yield" => {
            (Keyword, Color::Magenta)
        }
        "abs" | "aiter" | "all" | "anext" | "any" | "ascii" | "bin" | "bool" | "breakpoint"
        | "bytearray" | "bytes" | "callable" | "chr" | "classmethod" | "compile" | "complex"
        | "delattr" | "dict" | "dir" | "divmod" | "enumerate" | "eval" | "exec" | "filter"
        | "float" | "format" | "frozenset" | "getattr" | "globals" | "hasattr" | "hash"
        | "help" | "hex" | "id" | "input" | "int" | "isinstance" | "issubclass" | "iter"
        | "len" | "list" | "locals" | "map" | "max" | "memoryview" | "min" | "next" | "object"
        | "oct" | "open" | "ord" | "pow" | "print" | "property" | "range" | "repr" | "reversed"
        | "round" | "set" | "setattr" | "slice" | "sorted" | "staticmethod" | "str" | "sum"
        | "super" | "tuple" | "type" | "vars" | "zip" => (Identifier, Color::Cyan),
        _ => (Identifier, Color::Reset),
    }
}

fn quoted_len(text: &str) -> usize {
    // Only ASCII delimiters and line endings can terminate a string, so each
    // returned offset is a character boundary even for unfinished UTF-8 text.
    let bytes = text.as_bytes();
    let quotes = if bytes.starts_with(&[bytes[0]; 3]) {
        3
    } else {
        1
    };
    let mut end = quotes;
    while end < bytes.len() {
        if bytes[end..].starts_with(&bytes[..quotes]) {
            return end + quotes;
        }
        match bytes[end] {
            b'\r' | b'\n' if quotes == 1 => break,
            b'\\' if bytes[end + 1..].starts_with(b"\r\n") => end += 3,
            b'\\' => end = (end + 2).min(bytes.len()),
            _ => end += 1,
        }
    }
    end
}

fn number_len(text: &str) -> usize {
    let base = match text.as_bytes() {
        [b'0', b'x' | b'X', ..] => Some(16),
        [b'0', b'o' | b'O', ..] => Some(8),
        [b'0', b'b' | b'B', ..] => Some(2),
        _ => None,
    };
    if let Some(radix) = base {
        let rest = text[2..].trim_start_matches(|c: char| c == '_' || c.is_digit(radix));
        return text.len() - rest.len();
    }
    let digit = |c: char| c == '_' || c.is_ascii_digit();
    let mut rest = text.trim_start_matches(digit);
    if let Some(fraction) = rest.strip_prefix('.') {
        rest = fraction.trim_start_matches(digit);
    }
    if let Some(exponent) = rest.strip_prefix(['e', 'E']) {
        let digits = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
        if digits.starts_with(|c: char| c.is_ascii_digit()) {
            rest = digits.trim_start_matches(digit);
        }
    }
    text.len() - rest.len() + usize::from(rest.starts_with(['j', 'J']))
}

pub(super) fn tokens(source: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < source.len() {
        let start = at;
        let rest = &source[start..];
        let first = rest.chars().next().unwrap();
        let (kind, color) = if first.is_whitespace() {
            at += rest.len() - rest.trim_start().len();
            (Whitespace, Color::Reset)
        } else if first == '#' {
            at += rest.find(['\r', '\n']).unwrap_or(rest.len());
            (LineComment, Color::DarkGrey)
        } else if matches!(first, '\'' | '"') {
            at += quoted_len(rest);
            (String, Color::Green)
        } else if first.is_ascii_digit()
            || (first == '.' && rest.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
        {
            at += number_len(rest);
            (Integer, Color::Yellow)
        } else if first == '_' || first.is_alphabetic() {
            let tail = rest.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_');
            at += rest.len() - tail.len();
            let name = &source[start..at];
            if tail.starts_with(['\'', '"'])
                && ["r", "u", "f", "b", "t", "fr", "rf", "br", "rb", "tr", "rt"]
                    .iter()
                    .any(|p| name.eq_ignore_ascii_case(p))
            {
                at += quoted_len(tail);
                (String, Color::Green)
            } else if source[..start].ends_with('.') {
                (Identifier, Color::Reset)
            } else {
                word(name)
            }
        } else {
            at += first.len_utf8();
            (Symbol, Color::Reset)
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn colors(source: &str) -> Vec<(&str, Color)> {
        let mut end = 0;
        let mut spans = Vec::new();
        for t in tokens(source) {
            assert_eq!(t.piece.start, end);
            assert!(t.piece.end > end);
            end = t.piece.end;
            if t.piece.kind != Whitespace {
                spans.push((t.piece.text(source), t.color));
            }
        }
        assert_eq!(end, source.len());
        spans
    }

    #[test]
    fn unicode_names_keywords_builtins_and_numbers_have_distinct_spans() {
        use Color::*;
        assert_eq!(
            colors("async def 예제():\n    print(0xFF, .2e-4j, 1_000)\n    return None"),
            [
                ("async", Magenta),
                ("def", Magenta),
                ("예제", Reset),
                ("(", Reset),
                (")", Reset),
                (":", Reset),
                ("print", Cyan),
                ("(", Reset),
                ("0xFF", Yellow),
                (",", Reset),
                (".2e-4j", Yellow),
                (",", Reset),
                ("1_000", Yellow),
                (")", Reset),
                ("return", Magenta),
                ("None", Yellow)
            ]
        );
    }

    #[test]
    fn strings_and_comments_hide_embedded_brackets_across_lines() {
        use Color::*;
        let doc = "\"\"\"문서\r\n# [ ]\r\n\"\"\"";
        let text = format!("{doc}\nFr'{{이름}}#' b\"\\\"(\" # )\n'''open\n# text");
        assert_eq!(
            colors(&text),
            [
                (doc, Green),
                ("Fr'{이름}#'", Green),
                ("b\"\\\"(\"", Green),
                ("# )", DarkGrey),
                ("'''open\n# text", Green)
            ]
        );
        assert!(tokens(&text).iter().all(|t| t.piece.kind != Symbol));
    }

    #[test]
    fn single_quotes_recover_on_newline_unless_escaped() {
        use Color::*;
        assert_eq!(
            colors("'a\\\r\nb'\r\n'한글\r\npass"),
            [("'a\\\r\nb'", Green), ("'한글", Green), ("pass", Magenta),]
        );
    }
}
