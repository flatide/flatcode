//! Turn LSP navigation, hover and formatting replies into local editor data.
use super::line_starts;
use propertee_cli::dap_wire::as_map;
use propertee_core::value::Value;
use std::path::PathBuf;

// LSP counts UTF-16 code units from the start of a zero-based line.
type Position = (usize, usize);

fn position(value: &Value) -> Option<Position> {
    let point = value.as_object()?;
    let index = |key| match point.get(key)? {
        Value::Int(n) => usize::try_from(n).ok(),
        _ => None,
    };
    Some((index("line")?, index("character")?))
}

fn range(value: &Value) -> Option<(Position, Position)> {
    let range = value.as_object()?;
    let start = position(&range.get("start")?)?;
    let end = position(&range.get("end")?)?;
    (start <= end).then_some((start, end))
}

// Walk forward from an already validated offset. Never split a surrogate
// pair, step into a CRLF, or silently clamp a malformed edit to the line end.
fn advance(source: &str, mut byte: usize, from: Position, to: Position) -> Option<usize> {
    let lines = to.0.checked_sub(from.0)?;
    let mut units = if lines == 0 {
        to.1.checked_sub(from.1)?
    } else {
        byte += line_starts(&source[byte..]).nth(lines)?;
        to.1
    };
    let mut chars = source[byte..].chars();
    while units > 0 {
        let ch = chars.next()?;
        if matches!(ch, '\r' | '\n') {
            return None;
        }
        units = units.checked_sub(ch.len_utf16())?;
        byte += ch.len_utf8();
    }
    Some(byte)
}

pub(crate) fn byte_index(source: &str, line: usize, character: usize) -> Option<usize> {
    advance(source, 0, (0, 0), (line, character))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub path: PathBuf,
    pub line: usize,
    pub character: usize,
    pub end_line: usize,
    pub end_character: usize,
}

pub(super) fn local_path(uri: &str) -> Option<PathBuf> {
    let (scheme, path) = uri.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") || path.contains(['?', '#']) {
        return None;
    }
    let path = if let Some(rest) = path.strip_prefix("//") {
        let (host, path) = rest.split_at(rest.find('/')?);
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
        path
    } else {
        path
    };
    if !path.starts_with('/') {
        return None;
    }
    let mut bytes = path.bytes();
    let mut decoded = Vec::with_capacity(path.len());
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let hi = char::from(bytes.next()?).to_digit(16)?;
            let lo = char::from(bytes.next()?).to_digit(16)?;
            (hi * 16 + lo) as u8
        } else {
            byte
        });
    }
    let path = String::from_utf8(decoded).ok()?;
    if path.starts_with("//") || path.chars().any(char::is_control) {
        return None;
    }
    #[cfg(windows)]
    {
        // Never let an encoded backslash turn a local URI into a network path.
        if path.starts_with("/\\") {
            return None;
        }
        if let [b'/', drive, b':', b'/' | b'\\', ..] = path.as_bytes() {
            return drive
                .is_ascii_alphabetic()
                .then(|| PathBuf::from(path[1..].replace('/', r"\")));
        }
    }
    Some(PathBuf::from(path))
}

pub(crate) fn definition(result: Option<&Value>) -> Option<Target> {
    let location = match result? {
        Value::Array(list) => as_map(list.get(0).ok()?.as_ref()),
        single => as_map(Some(single)),
    };
    let (uri, selection) = match location.get("targetUri") {
        Some(uri) => (
            uri,
            location
                .get("targetSelectionRange")
                .or_else(|| location.get("targetRange"))?,
        ),
        None => (location.get("uri")?, location.get("range")?),
    };
    let ((line, character), (end_line, end_character)) = range(selection)?;
    Some(Target {
        path: local_path(uri.as_str()?)?,
        line,
        character,
        end_line,
        end_character,
    })
}

const HOVER_BYTES: usize = 8192;

pub(crate) fn hover(result: Option<&Value>) -> Option<String> {
    let contents = result?.as_object()?.get("contents")?;
    let items = contents.as_array().ok()?.unwrap_or_else(|| vec![contents]);
    // Treat Markdown as text. Don't run commands, follow links or send escape
    // sequences from a language server to the user's terminal.
    let mut body = String::new();
    for item in items {
        let text = item
            .as_object()
            .and_then(|obj| obj.get("value"))
            .unwrap_or(item);
        let Some(part) = text.as_str() else {
            continue;
        };
        if part.is_empty() {
            continue;
        }
        if !body.is_empty() {
            body.push('\n');
        }
        let n = part.floor_char_boundary(HOVER_BYTES - body.len());
        body.push_str(&part[..n]);
        if n < part.len() || body.len() == HOVER_BYTES {
            break;
        }
    }
    let clean = crate::clipboard::source_text(&body, 0..body.len());
    let clean = clean
        .trim()
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', " ");
    (!clean.is_empty()).then_some(clean)
}

pub(crate) fn format(source: &str, result: Option<&Value>) -> Option<String> {
    let mut edits = Vec::new();
    for item in result?.as_array().ok()?? {
        let edit = item.as_object()?;
        let (start, end) = range(&edit.get("range")?)?;
        edits.push((start, end, edit.get("newText")?));
    }
    // All edits refer to the same snapshot. A stable sort preserves the
    // server's ordering of multiple insertions at the same position.
    edits.sort_by_key(|(start, _, _)| *start);
    let mut output = String::with_capacity(source.len());
    let (mut previous, mut byte) = ((0, 0), 0);
    for (start, end, replacement) in edits {
        let at = advance(source, byte, previous, start)?;
        output.push_str(&source[byte..at]);
        output.push_str(replacement.as_str()?);
        byte = advance(source, at, start, end)?;
        previous = end;
    }
    output.push_str(&source[byte..]);
    (!output.trim().is_empty() || source.trim().is_empty()).then_some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use propertee_cli::dap_wire::obj;

    fn span(start: Position, end: Position) -> Value {
        let point = |(line, column): Position| {
            Value::from(obj([
                ("line", Value::Int(line as i64)),
                ("character", Value::Int(column as i64)),
            ]))
        };
        obj([("start", point(start)), ("end", point(end))]).into()
    }

    fn edit(start: Position, end: Position, new_text: &str) -> Value {
        obj([("range", span(start, end)), ("newText", new_text.into())]).into()
    }

    #[test]
    fn definition_uses_the_first_link_and_selects_its_name() {
        let place = span((1, 2), (1, 6));
        let uri = "file:///tmp/%ED%95%9C%20%23.tee";
        let location = obj([("uri", uri.into()), ("range", place.clone())]).into();
        let link = obj([
            ("targetUri", uri.into()),
            ("targetRange", span((1, 0), (4, 3))),
            ("targetSelectionRange", place),
        ])
        .into();
        let target = Target {
            path: "/tmp/한 #.tee".into(),
            line: 1,
            character: 2,
            end_line: 1,
            end_character: 6,
        };
        assert_eq!(definition(Some(&location)), Some(target));
        let links = Value::array(vec![link, Value::Null]);
        assert_eq!(definition(Some(&links)), definition(Some(&location)));
        assert_eq!(definition(Some(&Value::Null)), None);
    }

    #[test]
    #[cfg(windows)]
    fn windows_file_uris_preserve_drive_and_non_ascii_paths() {
        let path = PathBuf::from(r"C:\My Docs\한 #.tee");
        let uri = super::super::uri(&path);
        assert_eq!(uri, "file:///C:/My%20Docs/%ED%95%9C%20%23.tee");
        assert_eq!(
            super::super::uri(std::path::Path::new(r"\\?\c:\My Docs\한 #.tee")),
            uri
        );
        assert_eq!(local_path(&uri).as_ref(), Some(&path));
        assert_eq!(local_path(&uri.replace("C:", "C%3A")), Some(path));
        assert_eq!(local_path("file:///%5Cserver%5Cshare"), None);
    }

    #[test]
    fn accepts_only_local_absolute_file_uris_with_valid_escapes() {
        for uri in ["file://localhost/a%25+b", "file:/a%25+b"] {
            assert_eq!(local_path(uri), Some("/a%+b".into()));
        }
        for uri in [
            "https://host/f",
            "file://host/f",
            "file:////host/f",
            "file:a.tee",
            "file:///a%00b",
            "file:///a%FF",
            "file:///a%ZZ",
            "file:///a%",
            "file:///a?b",
        ] {
            assert_eq!(local_path(uri), None, "{uri}");
        }
    }

    #[test]
    fn hover_reads_markup_and_marked_strings_without_terminal_commands() {
        let show = |value| hover(Some(&obj([("contents", value)]).into()));
        let markup = obj([("kind", "markdown".into()), ("value", "**함수**".into())]);
        assert_eq!(show(markup.into()).as_deref(), Some("**함수**"));
        let marked = obj([
            ("language", "propertee".into()),
            ("value", "PRINT(x)".into()),
        ]);
        let docs = "\x1b[31mred\x1b[0m\x1b]52;c;ZXZpbA==\x07\r\n한글";
        let list = Value::array(vec![marked.into(), docs.into()]);
        assert_eq!(show(list).as_deref(), Some("PRINT(x)\nred\n한글"));
        assert!(show(Value::Null).is_none());
        let long = show("한".repeat(HOVER_BYTES).into()).unwrap();
        assert_eq!(long.len(), HOVER_BYTES / 3 * 3);
    }

    #[test]
    fn utf16_positions_handle_crlf_lone_cr_and_pairs() {
        let source = "a\r\n😀한\rz\n";
        assert_eq!(byte_index(source, 0, 1), Some(1));
        assert_eq!(byte_index(source, 0, 2), None);
        assert_eq!(byte_index(source, 1, 1), None);
        assert_eq!(byte_index(source, 1, 2), Some(7));
        assert_eq!(byte_index(source, 2, 0), Some(11));
        assert_eq!(byte_index(source, 3, 0), Some(source.len()));
        assert_eq!(byte_index(source, 4, 0), None);
    }

    #[test]
    fn formatting_interprets_each_edit_against_the_original_document() {
        let source = "a=1\r\n😀한 b\nok";
        let edits = Value::array(vec![
            edit((1, 2), (1, 3), "x"),
            edit((0, 1), (0, 1), " "),
            edit((1, 5), (2, 0), "\r\n"),
            edit((0, 1), (0, 2), "= "),
            edit((2, 2), (2, 2), "!"),
        ]);
        assert_eq!(
            format(source, Some(&edits)).as_deref(),
            Some("a = 1\r\n😀x b\r\nok!")
        );
        assert_eq!(
            format(source, Some(&Value::array(vec![]))).as_deref(),
            Some(source)
        );
    }

    #[test]
    fn a_bad_or_overlapping_edit_rejects_the_whole_reply() {
        let source = "a😀bc";
        for invalid in [
            edit((0, 2), (0, 3), "partial pair"),
            edit((0, 4), (0, 3), "reversed"),
            edit((0, 3), (0, 6), "beyond end"),
            edit((1, 0), (1, 1), "missing line"),
            edit((0, 0), (0, 3), "overlap"),
            Value::Null,
        ] {
            let edits = Value::array(vec![edit((0, 0), (0, 1), "A"), invalid]);
            assert!(format(source, Some(&edits)).is_none());
        }
        assert!(format(source, Some(&Value::Null)).is_none());
    }
}
