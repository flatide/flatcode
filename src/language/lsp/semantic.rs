//! ProperTee semantic colors. The server chooses the order of its legend.
use super::line_starts;
use crate::language::Syntax;
use crossterm::style::Color;
use propertee_cli::dap_wire::as_map;
use propertee_core::value::{Obj, Value};

pub(crate) const TOKEN_TYPES: [&str; 10] = [
    "keyword",
    "string",
    "number",
    "comment",
    "operator",
    "function",
    "parameter",
    "variable",
    "property",
    "namespace",
];
pub(crate) const TOKEN_MODIFIERS: [&str; 4] =
    ["declaration", "defaultLibrary", "readonly", "static"];

pub(crate) struct Legend {
    types: Vec<String>,
    library: u32,
}

pub(crate) struct Span {
    start: usize,
    end: usize,
    color: Color,
}

impl Legend {
    pub(crate) fn from_provider(provider: &Obj) -> Option<Self> {
        if !matches!(
            provider.get("full"),
            Some(Value::Bool(true) | Value::Object(_))
        ) {
            return None;
        }
        let legend = as_map(provider.get("legend"));
        let types = legend
            .get("tokenTypes")?
            .as_array()
            .ok()??
            .iter()
            .map(|t| t.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()?;
        let modifiers = legend.get("tokenModifiers")?.as_array().ok()??;
        let library = modifiers
            .iter()
            .position(|m| m.as_str() == Some("defaultLibrary"))
            .and_then(|i| 1_u32.checked_shl(i.try_into().ok()?))
            .unwrap_or(0);
        Some(Self { types, library })
    }

    pub(crate) fn decode(&self, source: &str, result: &Obj) -> Option<Vec<Span>> {
        let data = result.get("data")?.as_array().ok()??;
        let (rows, remainder) = data.as_chunks::<5>();
        if !remainder.is_empty() {
            return None;
        }
        let mut starts = line_starts(source).skip(1);
        let mut spans = Vec::with_capacity(rows.len());
        let (mut end, mut previous_len) = (0, 0);
        for [lines, columns, length, kind, modifiers] in rows {
            let lines = unsigned(lines)?;
            let length = unsigned(length)?;
            if length == 0 {
                return None;
            }
            // Same-line deltas refer to the previous start. Continue from its end
            // instead, so even a long line is scanned once and overlaps fail.
            if lines != 0 {
                end = starts.nth(lines as usize - 1)?;
                previous_len = 0;
            }
            let start = advance(source, end, unsigned(columns)?.checked_sub(previous_len)?)?;
            end = advance(source, start, length)?;
            previous_len = length;
            let library = unsigned(modifiers)? & self.library != 0;
            let color = match self.types.get(unsigned(kind)? as usize)?.as_str() {
                "keyword" if matches!(&source[start..end], "true" | "false" | "null") => {
                    Color::Yellow
                }
                "keyword" => Color::Magenta,
                "string" => Color::Green,
                "number" => Color::Yellow,
                "comment" => Color::DarkGrey,
                "function" | "variable" if library => Color::Cyan,
                "function" => Color::Blue,
                "parameter" => Color::DarkCyan,
                "namespace" => Color::DarkMagenta,
                "operator" | "variable" | "property" => Color::Reset,
                _ => continue,
            };
            spans.push(Span { start, end, color });
        }
        Some(spans)
    }
}

fn unsigned(value: &Value) -> Option<u32> {
    match value {
        Value::Int(n) => u32::try_from(*n).ok(),
        _ => None,
    }
}

// Reject a position inside a surrogate pair, beyond the line or beyond EOF.
fn advance(source: &str, mut byte: usize, mut units: u32) -> Option<usize> {
    let mut chars = source[byte..].chars();
    while units != 0 {
        let ch = chars.next()?;
        if matches!(ch, '\r' | '\n') {
            return None;
        }
        units = units.checked_sub(ch.len_utf16() as u32)?;
        byte += ch.len_utf8();
    }
    Some(byte)
}

/// Only recolor matching pieces. Navigation, bracket matching and completion
/// depend on the local boundaries, including whole multiline strings/comments.
pub(crate) fn apply(syntax: &mut Syntax, spans: &[Span]) {
    let mut tokens = syntax.tokens.iter_mut().peekable();
    for span in spans {
        while tokens.next_if(|t| t.piece.start < span.start).is_some() {}
        let Some(token) = tokens.peek_mut() else {
            break;
        };
        if token.piece.start == span.start && token.piece.end == span.end {
            token.color = span.color;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use propertee_cli::dap_wire::obj;

    fn legend(types: &[&str], modifiers: &[&str]) -> Legend {
        let array = |items: &[&str]| Value::array(items.iter().copied().map(Value::from).collect());
        let legend = obj([
            ("tokenTypes", array(types)),
            ("tokenModifiers", array(modifiers)),
        ]);
        Legend::from_provider(&obj([("full", true.into()), ("legend", legend.into())])).unwrap()
    }

    fn result(data: &[i64]) -> Obj {
        obj([(
            "data",
            Value::array(data.iter().copied().map(Value::Int).collect()),
        )])
    }

    #[test]
    fn server_legend_controls_builtin_and_user_function_colors() {
        let legend = legend(
            &["function", "parameter", "variable", "keyword"],
            &["readonly", "static", "defaultLibrary"],
        );
        let source = "add(x) _ARGS FRESH true";
        let spans = legend
            .decode(
                source,
                &result(&[
                    0, 0, 3, 0, 0, // add
                    0, 4, 1, 1, 0, // x
                    0, 3, 5, 2, 7, // _ARGS
                    0, 6, 5, 0, 4, // FRESH (a new built-in)
                    0, 6, 4, 3, 0, // true
                ]),
            )
            .unwrap();
        let mut syntax = Syntax::new(source);
        apply(&mut syntax, &spans);
        let colors: Vec<_> = syntax
            .tokens
            .iter()
            .filter(|t| t.color != Color::Reset)
            .map(|t| t.color)
            .collect();
        assert_eq!(
            colors,
            [
                Color::Blue,
                Color::DarkCyan,
                Color::Cyan,
                Color::Cyan,
                Color::Yellow
            ]
        );
    }

    #[test]
    fn utf16_deltas_preserve_multiline_lexical_tokens() {
        let legend = legend(&TOKEN_TYPES, &TOKEN_MODIFIERS);
        let source = "\"😀한\" f\r\n/*a\r🐦*/ alias::run\n\nz";
        let spans = legend
            .decode(
                source,
                &result(&[
                    0, 0, 5, 1, 0, // string
                    0, 6, 1, 5, 0, // f
                    1, 0, 3, 3, 0, // first part of block comment
                    1, 0, 4, 3, 0, // second part
                    0, 5, 5, 9, 0, // alias
                    0, 7, 3, 5, 0, // run
                    2, 0, 1, 6, 0, // z
                ]),
            )
            .unwrap();
        let mut syntax = Syntax::new(source);
        apply(&mut syntax, &spans);
        let ink = |s: &str| {
            syntax
                .tokens
                .iter()
                .find(|t| t.piece.text(source) == s)
                .unwrap()
                .color
        };
        assert_eq!(ink("f"), Color::Blue);
        assert_eq!(ink("/*a\r🐦*/"), Color::DarkGrey);
        assert_eq!(ink("alias"), Color::DarkMagenta);
        assert_eq!(ink("run"), Color::Blue);
        assert_eq!(ink("z"), Color::DarkCyan);
    }

    #[test]
    fn invalid_token_streams_are_discarded_as_a_whole() {
        let legend = legend(&TOKEN_TYPES, &TOKEN_MODIFIERS);
        for bad in [
            &[0, 0, 2, 0][..],               // truncated
            &[0, 1, 1, 0, 0],                // split surrogate
            &[0, 0, 3, 0, 0],                // crosses newline
            &[0, 0, 2, 0, 0, 0, 0, 2, 0, 0], // overlap
            &[0, 0, 2, 10, 0],               // invalid legend index
            &[1, -1, 1, 0, 0],
            &[2, 0, 1, 0, 0],
        ] {
            assert!(legend.decode("😀\ny", &result(bad)).is_none(), "{bad:?}");
        }
    }
}
