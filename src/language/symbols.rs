//! Local symbol lookup for servers without definition or hover support.
//! Work from tokens so an unfinished call does not prevent navigation.
use super::{Piece, PieceKind, Syntax};
use propertee_core::builtin::docs;
use std::ops::Range;
use std::path::Path;

#[derive(Clone, Copy)]
enum Symbol<'a> {
    Builtin(&'static docs::BuiltinDoc),
    Imported(&'a str),
    Function,
    Alias(Piece),
    Parameter(Piece),
    Variable(Piece),
}

impl Syntax {
    fn identifier_at(&self, at: usize) -> Option<(usize, Piece)> {
        let index = self.tokens.partition_point(|t| t.piece.end <= at);
        let piece = self.tokens.get(index)?.piece;
        (piece.kind == PieceKind::Identifier && piece.start <= at).then_some((index, piece))
    }

    pub(crate) fn symbol_range(&self, source: &str, at: usize) -> Option<Range<usize>> {
        let (_, piece) = self.identifier_at(at)?;
        source.get(piece.start..piece.end)?;
        Some(piece.start..piece.end)
    }

    fn symbol<'a>(&self, source: &'a str, at: usize) -> Option<(&'a str, Symbol<'a>)> {
        let (index, id) = self.identifier_at(at)?;
        let name = id.text(source);
        let prev = self
            .code_tokens(0..index)
            .next_back()
            .map(|p| p.text(source));
        let next = self.code_tokens(index + 1..self.tokens.len()).next();
        if matches!(prev, Some("." | "import" | "thread")) {
            return None;
        }
        if let Some(alias) = self.qualifier(source, index) {
            return Some((name, Symbol::Imported(alias)));
        }
        if prev == Some("as")
            || next.is_some_and(|p| {
                p.text(source) == "::" && !source[id.end..p.start].contains(['\r', '\n'])
            })
        {
            let mut tokens = self.code_tokens(0..index + 1).peekable();
            while let Some(piece) = tokens.next() {
                if piece.text(source) == "as" {
                    if let Some(&alias) = tokens.peek().filter(|p| p.text(source) == name) {
                        return Some((name, Symbol::Alias(alias)));
                    }
                }
            }
            return None;
        }
        if next.is_some_and(|p| p.text(source) == "(") && prev != Some("::") {
            return Some((
                name,
                docs::doc(name).map_or(Symbol::Function, Symbol::Builtin),
            ));
        }
        let binding = self.binding(source, id, prev == Some("::"));
        Some((
            name,
            binding.or_else(|| docs::doc(name).map(Symbol::Builtin))?,
        ))
    }

    // Keep only the first binding for the name under the pointer. An ordinary
    // loop/conditional shares its parent scope. Functions and multi setup do not.
    fn binding(&self, source: &str, id: Piece, global: bool) -> Option<Symbol<'static>> {
        #[derive(Default)]
        struct Scope {
            depth: usize,
            binding: Option<Symbol<'static>>,
            result: Option<Symbol<'static>>,
        }

        let name = id.text(source);
        let mut scopes = vec![Scope::default()];
        let mut header = None;
        let mut depth = 0;
        let mut prev = "";
        let mut code = self.code_tokens(0..self.tokens.len()).peekable();
        while let Some(piece) = code.next() {
            let text = piece.text(source);
            match text {
                "function" | "multi" => header = Some((text, Scope::default())),
                "if" => depth += 1,
                "do" => {
                    depth += 1;
                    if let Some((_, mut frame)) = header.take() {
                        frame.depth = depth;
                        scopes.push(frame);
                    }
                }
                "monitor" if scopes.last()?.depth == depth && depth > 0 => {
                    let frame = scopes.last_mut()?;
                    frame.binding = frame.result;
                }
                "end" if depth > 0 => {
                    if scopes.last()?.depth == depth {
                        scopes.pop();
                    }
                    depth -= 1;
                }
                _ if text == name && piece.kind == PieceKind::Identifier => {
                    if let Some(("function", frame)) = &mut header {
                        if prev != "function" {
                            frame.binding = Some(Symbol::Parameter(piece));
                        }
                        if piece.start == id.start {
                            return frame.binding;
                        }
                    }
                    if let Some(("multi", frame)) = &mut header {
                        if prev == "multi" {
                            frame.result = Some(Symbol::Variable(piece));
                        }
                    }
                    let next = code.peek().map(|p| p.text(source));
                    if prev != "."
                        && (matches!(next, Some("=" | "in"))
                            || prev == "loop" && next == Some(",")
                            || prev == "multi"
                            || matches!(prev, "onerror" | "onstop" | "otherwise")
                                && next == Some("do"))
                    {
                        let scope = if prev == "::" {
                            &mut scopes[0]
                        } else {
                            scopes.last_mut()?
                        };
                        scope.binding.get_or_insert(Symbol::Variable(piece));
                    }
                }
                _ => {}
            }
            if !global && piece.start == id.start {
                return scopes.last()?.binding;
            }
            prev = text;
        }
        scopes[0].binding
    }

    pub(crate) fn local_definition(&self, source: &str, at: usize) -> Option<Range<usize>> {
        let (name, symbol) = self.symbol(source, at)?;
        match symbol {
            Symbol::Builtin(_) | Symbol::Imported(_) => None,
            Symbol::Function => self.definition_range(source, name),
            Symbol::Alias(id) | Symbol::Parameter(id) | Symbol::Variable(id) => {
                Some(id.start..id.end)
            }
        }
    }

    pub(crate) fn local_hover(
        &self,
        source: &str,
        at: usize,
        path: Option<&Path>,
        korean: bool,
    ) -> Option<String> {
        let (name, symbol) = self.symbol(source, at)?;
        Some(match symbol {
            Symbol::Builtin(doc) if korean => format!(
                "{}\n{}\n반환값: {}",
                doc.signature, doc.description_ko, doc.returns_ko
            ),
            Symbol::Builtin(doc) => format!(
                "{}\n{}\nReturns: {}",
                doc.signature, doc.description, doc.returns
            ),
            Symbol::Imported(alias) => {
                let function = self
                    .module_functions(source, path?, alias)?
                    .find(|f| f.name.name == name)?;
                let args: Vec<_> = function.params.iter().map(|p| p.name.as_str()).collect();
                format!("{alias}::{name}({})", args.join(", "))
            }
            Symbol::Function => format!("{name}({})", self.local_parameters(source, name)?),
            Symbol::Alias(_) => {
                let import = self
                    .imports(source)
                    .into_iter()
                    .find(|i| i.alias.name == name)?;
                let mut module = import.module_id();
                if let Some(v) = import.version {
                    module.push('.');
                    module.push_str(&v.digits);
                }
                format!("import {module} as {name}")
            }
            Symbol::Parameter(id) | Symbol::Variable(id) => {
                let line = source[..id.start].split('\n').count()
                    + super::lone_returns(&source[..id.start]).count();
                let parameter = matches!(symbol, Symbol::Parameter(_));
                if korean {
                    let kind = if parameter { "매개변수" } else { "변수" };
                    format!("{kind} {name} · {line}행")
                } else {
                    let kind = if parameter { "Parameter" } else { "Variable" };
                    format!("{kind} {name} · line {line}")
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_hover_uses_engine_docs_and_skips_non_code() {
        let text = "PROGRESS(\"PROGRESS\") // PROGRESS\nobj.PROGRESS";
        let syntax = Syntax::new(text);
        assert_eq!(syntax.symbol_range(text, 7), Some(0..8));
        assert_eq!(syntax.symbol_range(text, 8), None);
        assert_eq!(syntax.local_definition(text, 0), None);
        for (ko, description) in [(true, "진행"), (false, "Returns")] {
            let info = syntax.local_hover(text, 3, None, ko).unwrap();
            assert!(info.starts_with("PROGRESS(value)\n"));
            assert!(info.contains(description));
        }
        for (at, _) in text.match_indices("PROGRESS").skip(1) {
            assert!(syntax.local_hover(text, at, None, false).is_none());
        }
    }

    #[test]
    fn declarations_respect_parameters_and_explicit_globals_in_an_unfinished_call() {
        let text = "x = 0\nfunction f(x) do\n if true then y = x end\n PRINT(x, ::x, y, f(";
        let s = Syntax::new(text);
        let at = text.find("PRINT(").unwrap() + 6;
        assert_eq!(s.local_definition(text, at), Some(17..18));
        assert_eq!(s.local_definition(text, at + 5), Some(0..1));
        assert_eq!(
            s.local_definition(text, at + 8).unwrap().start,
            text.find("y =").unwrap()
        );
        assert_eq!(s.local_definition(text, at + 11), Some(15..16));
        assert_eq!(s.local_hover(text, at + 11, None, false).unwrap(), "f(x)");
        assert_eq!(
            s.local_hover(text, at, None, false).unwrap(),
            "Parameter x · line 2"
        );
    }

    #[test]
    fn setup_and_other_function_locals_do_not_leak() {
        let text = "function f(item) do item = 1 end\nmulti r do item = 2 monitor 1 PRINT(r) end\nPRINT(item)";
        let s = Syntax::new(text);
        assert_eq!(s.local_definition(text, text.rfind("item").unwrap()), None);
        assert_eq!(
            s.local_definition(text, text.find("(r)").unwrap() + 1)
                .unwrap()
                .start,
            text.find("r do").unwrap()
        );
    }

    #[test]
    fn imported_function_hover_uses_the_requested_version_and_never_jumps_locally() {
        let dir = crate::tests::Scratch::new();
        std::fs::write(dir.path("util.2.tee"), "function inc(a, b) do end").unwrap();
        let text = "import util.2 as m\nfunction inc(x) do end\nm::inc(";
        let s = Syntax::new(text);
        let alias = text.rfind("m::").unwrap();
        let path = dir.path("main.tee");
        assert_eq!(s.local_definition(text, alias), Some(17..18));
        assert_eq!(s.local_definition(text, alias + 3), None);
        assert_eq!(
            s.local_hover(text, alias, None, false).unwrap(),
            "import util.2 as m"
        );
        assert_eq!(
            s.local_hover(text, alias + 3, Some(&path), false).unwrap(),
            "m::inc(a, b)"
        );
    }
}
