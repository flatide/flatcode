use super::{PieceKind, Syntax};
use std::ops::Range;
use std::path::Path;

// The ProperTee registry exposes names but no parameter metadata. Keep these in
// sync with the playground and the native implementations (notably SHELL).
fn builtin_parameters(name: &str) -> Option<&'static str> {
    Some(match name {
        "PRINT" | "SUM" | "MAX" | "MIN" => "args...",
        "PRINTF" | "FORMAT" => "format, values...",
        "ABS" => "n",
        "FLOOR" | "CEIL" | "ROUND" | "TRUNC" => "n, [digits]",
        "RANDOM" => "min, max",
        "TO_STRING" | "TYPE_OF" | "LEN" | "JSON_FORMAT" | "IS_RESULT" => "value",
        "TO_NUMBER" | "UPPERCASE" | "LOWERCASE" | "TRIM" | "WORDS" | "CHARS" | "JSON_PARSE" => "s",
        "SUBSTRING" => "s, start, [length]",
        "SPLIT" => "s, delimiter",
        "JOIN" => "arr, [separator]",
        "CONTAINS" => "collection, value",
        "STARTS_WITH" => "s, prefix",
        "ENDS_WITH" => "s, suffix",
        "FIND" | "FIND_FIRST" | "FIND_LAST" => "s, sub",
        "MATCHES" | "REGEX_FIND" | "REGEX_FIND_ALL" => "s, pattern",
        "REPLACE" => "s, target, replacement",
        "TEXT" => "n, pattern",
        "ALIGN_LEFT" | "ALIGN_RIGHT" | "ALIGN_CENTER" => "value, width",
        "PUSH" => "arr, values...",
        "POP" | "SORT" | "SORT_DESC" | "REVERSE" => "arr",
        "CONCAT" => "arrays...",
        "SLICE" => "arr, start, [count]",
        "SORT_BY" | "SORT_BY_DESC" => "arr, key",
        "HAS_KEY" | "GET" => "obj, key, ...",
        "KEYS" | "VALUES" | "ENTRIES" => "obj",
        "MERGE" => "obj1, obj2",
        "REMOVE_KEY" => "obj, key",
        "FAIL" => "message",
        "UNWRAP" => "result, [message]",
        "OK" | "ERR" => "[value]",
        "SLEEP" => "ms",
        "MILTIME" | "DATE" | "TIME" => "",
        "STOP_THREAD" | "KILL_THREAD" => "keys, [reason]",
        "ENV" => "name, [default]",
        "FILE_EXISTS" | "FILE_INFO" | "READ_FILE" | "FILE_LINES" | "READ_JSON_FILE" | "MKDIR"
        | "DELETE_FILE" => "path",
        "READ_LINES" => "path, [start], [count]",
        "WRITE_FILE" | "APPEND_FILE" => "path, content",
        "WRITE_JSON_FILE" => "path, value",
        "WRITE_LINES" => "path, lines",
        "LIST_DIR" | "LIST_DIR_NAMES" => "path, [pattern]",
        "SHELL" => "cmd, [options]",
        "SHELL_CTX" => "cwd, [env], [timeout]",
        "HTTP_GET" => "url, [options]",
        "HTTP_POST" => "url, body, [options]",
        "HTTP" => "method, url, [options]",
        _ => return None,
    })
}

pub struct Signature {
    pub label: String,
    pub active: Range<usize>,
    pub start: usize,
    open: usize,
}

impl Signature {
    fn select(&mut self, argument: usize) {
        self.active = 0..0;
        let Some((name, rest)) = self.label.split_once('(') else {
            return;
        };
        let mut start = name.len() + 1;
        let params = rest.split(')').next().unwrap_or_default();
        for (i, param) in params.split(", ").enumerate() {
            if i == argument || param.ends_with("...") {
                self.active = start..start + param.len();
                break;
            }
            start += param.len() + 2;
        }
    }
}

impl Syntax {
    // Only commas at the current call's depth separate arguments. The lexer
    // already treats quoted strings and comments as indivisible tokens.
    fn enclosing_call(&self, source: &str, cursor: usize) -> Option<(usize, usize)> {
        let end = self.tokens.partition_point(|t| t.piece.end <= cursor);
        let mut depth = 0;
        let mut argument = 0;
        for (index, token) in self.tokens[..end].iter().enumerate().rev() {
            if token.piece.kind != PieceKind::Symbol {
                continue;
            }
            match token.piece.text(source) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" if depth > 0 => depth -= 1,
                "," if depth == 0 => argument += 1,
                "(" => {
                    let mut before = self.code_tokens(index).rev();
                    if before.next()?.kind == PieceKind::Identifier {
                        if before.next().is_some_and(|p| p.text(source) == "function") {
                            return None;
                        }
                        return Some((index, argument));
                    }
                    argument = 0;
                }
                "[" | "{" => argument = 0,
                _ => {}
            }
        }
        None
    }

    // A call under construction can make the program unparseable. Read just
    // the declaration header, including declarations later in the buffer.
    fn local_parameters(&self, source: &str, name: &str) -> Option<String> {
        let mut pieces = self.code_tokens(self.tokens.len());
        while let Some(piece) = pieces.next() {
            if piece.text(source) != "function" || pieces.next()?.text(source) != name {
                continue;
            }
            if pieces.next()?.text(source) != "(" {
                return None;
            }
            let mut params = Vec::new();
            for p in pieces {
                match p.text(source) {
                    ")" => return Some(params.join(", ")),
                    "," => {}
                    id if p.kind == PieceKind::Identifier => params.push(id),
                    _ => return None,
                }
            }
            break;
        }
        None
    }

    fn resolve_signature(
        &self,
        source: &str,
        index: usize,
        path: Option<&Path>,
    ) -> Option<Signature> {
        let id = self.code_tokens(index).next_back()?;
        let name = id.text(source);
        let before = self.tokens.partition_point(|t| t.piece.end <= id.start);
        let label = if let Some(alias) = self.qualifier(source, before) {
            let function = self
                .module_functions(source, path?, alias)?
                .find(|f| f.name.name == name)?;
            let params: Vec<_> = function.params.iter().map(|p| p.name.as_str()).collect();
            format!("{alias}::{name}({})", params.join(", "))
        } else if let Some(params) = builtin_parameters(name) {
            let alternate = match name {
                "RANDOM" => " | RANDOM()",
                "SHELL" => " | SHELL(ctx, cmd)",
                _ => "",
            };
            format!("{name}({params}){alternate}")
        } else {
            format!("{name}({})", self.local_parameters(source, name)?)
        };
        Some(Signature {
            label,
            active: 0..0,
            start: id.start,
            open: self.tokens[index].piece.start,
        })
    }

    pub fn signature(
        &self,
        source: &str,
        cursor: usize,
        path: Option<&Path>,
        previous: Option<Signature>,
    ) -> Option<Signature> {
        let (index, argument) = self.enclosing_call(source, cursor)?;
        // Keep the resolved signature while typing in this call. In particular,
        // do not read and parse an imported file on every keystroke or redraw.
        let mut hint = previous
            .filter(|hint| hint.open == self.tokens[index].piece.start)
            .or_else(|| self.resolve_signature(source, index, path))?;
        hint.select(argument);
        Some(hint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_registered_builtin_has_parameter_help() {
        for name in Syntax::new("").builtins {
            assert!(builtin_parameters(&name).is_some(), "{name}");
        }
    }
}
