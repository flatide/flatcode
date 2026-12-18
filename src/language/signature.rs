use super::{PieceKind, Syntax};
use propertee_cli::dap_wire::{as_list, as_map};
use propertee_core::builtin::docs::doc;
use propertee_core::value::{Obj, Value};
use std::ops::Range;
use std::path::Path;

pub struct Signature {
    pub label: String,
    pub active: Range<usize>,
    pub start: usize,
    open: usize,
}

impl Signature {
    pub(crate) fn from_lsp(
        result: &Obj,
        source: &str,
        open: usize,
        argument: usize,
    ) -> Option<Self> {
        if source.as_bytes().get(open) != Some(&b'(') {
            return None;
        }
        let index = |v: &Value| match v {
            Value::Int(n) => usize::try_from(*n).ok(),
            _ => None,
        };
        let forms = as_list(result.get("signatures"));
        let form = result.get("activeSignature").and_then(index).unwrap_or(0);
        let entry = as_map(forms.get(form).or_else(|| forms.first()));
        let label = entry.get("label")?.as_str()?;
        if label.chars().any(char::is_control) {
            return None;
        }
        // Anchor to the function name, just as for a local module call.
        let name = label.split_once('(')?.0.rsplit("::").next()?;
        let start = source[..open]
            .trim_end()
            .strip_suffix(name)
            .map_or(open, str::len);
        let mut hint = Self {
            label: label.to_owned(),
            active: 0..0,
            start,
            open,
        };
        let active = entry
            .get("activeParameter")
            .or_else(|| result.get("activeParameter"))
            .and_then(index)
            .unwrap_or(argument);
        let parameters = as_list(entry.get("parameters"));
        let parameter = as_map(parameters.get(active));
        if let Some(offsets @ Value::Array(_)) = parameter.get("label") {
            // LSP offsets count UTF-16 code units. The renderer slices UTF-8.
            let offsets = as_list(Some(offsets));
            let [a, b] = offsets.as_slice() else {
                return None;
            };
            let start = utf16_byte(label, index(a)?)?;
            let end = utf16_byte(label, index(b)?)?;
            if start > end {
                return None;
            }
            hint.active = start..end;
        } else {
            // ProperTee's plain labels use the same argument list syntax as local hints.
            hint.select(active);
        }
        Some(hint)
    }

    fn select(&mut self, argument: usize) {
        self.active = 0..0;
        // A local signature may include several forms, e.g. SHELL(cmd) | SHELL(ctx, cmd).
        let mut offset = 0;
        for form in self.label.split(" | ").flat_map(|f| f.split(" / ")) {
            let Some((name, rest)) = form.split_once('(') else {
                return;
            };
            let mut start = offset + name.len() + 1;
            let params = rest.split(')').next().unwrap_or_default();
            for (i, param) in params.split(", ").filter(|p| !p.is_empty()).enumerate() {
                if i == argument || param.ends_with("...") {
                    self.active = start..start + param.len();
                    return;
                }
                start += param.len() + 2;
            }
            offset += form.len() + " | ".len();
        }
    }
}

fn utf16_byte(label: &str, mut units: usize) -> Option<usize> {
    for (offset, ch) in label.char_indices() {
        if units == 0 {
            return Some(offset);
        }
        units = units.checked_sub(ch.len_utf16())?;
    }
    (units == 0).then_some(label.len())
}

impl Syntax {
    // The server can describe functions that the bundled engine does not know.
    pub(crate) fn signature_context(&self, source: &str, cursor: usize) -> Option<(usize, usize)> {
        let (index, argument) = self.enclosing_call(source, cursor)?;
        Some((self.tokens[index].piece.start, argument))
    }

    // Only commas at the current call's depth separate arguments. The lexer
    // already treats quoted strings and comments as indivisible tokens.
    fn enclosing_call(&self, source: &str, cursor: usize) -> Option<(usize, usize)> {
        let end = self.tokens.partition_point(|t| t.piece.end <= cursor);
        let mut depth = 0;
        let mut argument = 0;
        for (index, token) in self.tokens[..end].iter().enumerate().rev() {
            if token.piece.kind == PieceKind::Keyword
                && !matches!(
                    token.piece.text(source),
                    "and" | "or" | "not" | "true" | "false" | "null"
                )
            {
                return None;
            }
            if token.piece.kind != PieceKind::Symbol {
                continue;
            }
            match token.piece.text(source) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" if depth > 0 => depth -= 1,
                "," if depth == 0 => argument += 1,
                "(" => {
                    let mut before = self.code_tokens(0..index).rev();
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

    pub(super) fn local_parameters(&self, source: &str, name: &str) -> Option<String> {
        let (_, pieces) = self.function_header(source, name)?;
        let mut params = Vec::new();
        for p in pieces {
            match p.text(source) {
                ")" => return Some(params.join(", ")),
                "," => {}
                id if p.kind == PieceKind::Identifier => params.push(id),
                _ => return None,
            }
        }
        None
    }

    fn resolve_signature(
        &self,
        source: &str,
        index: usize,
        path: Option<&Path>,
    ) -> Option<Signature> {
        let id = self.code_tokens(0..index).next_back()?;
        let name = id.text(source);
        let before = self.tokens.partition_point(|t| t.piece.end <= id.start);
        let label = if let Some(alias) = self.qualifier(source, before) {
            let function = self
                .module_functions(source, path?, alias)?
                .find(|f| f.name.name == name)?;
            let params: Vec<_> = function.params.iter().map(|p| p.name.as_str()).collect();
            format!("{alias}::{name}({})", params.join(", "))
        } else if let Some(builtin) = doc(name) {
            builtin.signature.to_owned()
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
    use propertee_core::value::json;

    fn response(json: &str) -> Obj {
        as_map(Some(&json::parse(json).unwrap()))
    }

    #[test]
    fn remote_signature_context_tracks_nested_calls_without_resolving_them() {
        let text = "PRINT(\"한글\", m::custom([1,2], /* , */ PROGRESS(";
        let syntax = Syntax::new(text);
        assert_eq!(
            syntax.signature_context(text, text.len()),
            Some((text.len() - 1, 0))
        );
        assert_eq!(
            syntax.signature_context(text, text.find("PROGRESS").unwrap()),
            Some((text.find("([1").unwrap(), 1))
        );
        for text in ["function f(", "PROGRESS(1)", "// f(", "f(1\nif true then\n"] {
            assert_eq!(Syntax::new(text).signature_context(text, text.len()), None);
        }
    }

    #[test]
    fn bundled_signatures_select_the_first_form_accepting_the_argument() {
        for (text, active) in [
            ("RANDOM(", "min"),
            ("RANDOM(1,", "max"),
            ("SHELL(ctx,", "cmd"),
        ] {
            let hint = Syntax::new(text)
                .signature(text, text.len(), None, None)
                .unwrap();
            assert_eq!(&hint.label[hint.active.clone()], active);
            assert!(hint.active.start > hint.label.find('|').unwrap());
        }
    }

    #[test]
    fn remote_signatures_follow_the_selected_form_and_variadic_parameter() {
        let forms = response(
            r#"{
            "signatures":[
                {"label":"RANDOM()"},
                {"label":"RANDOM(min, max)","parameters":[{"label":"min"},{"label":"max"}]}
            ],
            "activeSignature":1,"activeParameter":1
        }"#,
        );
        let hint = Signature::from_lsp(&forms, "RANDOM(1,", 6, 1).unwrap();
        assert_eq!(hint.label, "RANDOM(min, max)");
        assert_eq!(&hint.label[hint.active], "max");
        let print = response(
            r#"{
            "signatures":[{"label":"PRINT(args...)","parameters":[{"label":"args..."}]}],
            "activeParameter":0
        }"#,
        );
        let hint = Signature::from_lsp(&print, "PRINT(1,2,", 5, 2).unwrap();
        assert_eq!(&hint.label[hint.active], "args...");
    }

    #[test]
    fn remote_parameter_offsets_respect_unicode_and_reject_broken_ranges() {
        let source = "x = m::read (";
        let open = source.len() - 1;
        let form = r#"{"signatures":[{
            "label":"m::read(😀, 한글)",
            "parameters":[{"label":[8,10]},{"label":RANGE}]
        }]}"#;
        let result = |range: &str| response(&form.replace("RANGE", range));
        let hint = Signature::from_lsp(&result("[12,14]"), source, open, 1).unwrap();
        assert_eq!(&hint.label[hint.active], "한글");
        assert_eq!(&source[hint.start..open], "read ");
        for range in ["[9,10]", "[12,800]", "[14,12]", "[-1,10]"] {
            assert!(Signature::from_lsp(&result(range), source, open, 1).is_none());
        }
    }

    #[test]
    fn every_registered_builtin_has_parameter_help() {
        for name in Syntax::new("").builtins {
            assert!(doc(&name).is_some(), "{name}");
        }
    }
}
