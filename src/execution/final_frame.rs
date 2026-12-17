//! ProperTee DAP discards the interpreter on exit. Insert private stops only in
//! the temporary entry source, after the last expression has actually run.
use super::Request;
use propertee_core::ast::{Fallback, Otherwise, Span, Stmt, StmtKind};
use propertee_core::parser;
use std::collections::BTreeSet;

pub(super) struct FinalFrame {
    pub source: String,
    pub scratch: String,
    pub show_result: bool,
    stops: BTreeSet<(u32, u32)>,
}

impl FinalFrame {
    pub fn prepare(request: &Request, show_result: bool) -> Option<Self> {
        let text = &request.text;
        // Never guess the boundaries of a statement in a newer dialect, or
        // turn an invalid return into a valid assignment.
        let program = parser::parse(text, &request.entry).ok()?;
        if parser::load_checks::first_violation(&program).is_some() {
            return None;
        }
        // Keep "name=" exactly as wide as "return" so stepping into calls
        // in the return expression still reports the original call site.
        let scratch = (0..1000)
            .map(|n| format!("_f{n:03}"))
            .find(|name| !text.contains(name) && request.options.props.get(name).is_none())?;
        let mut writer = Writer {
            text,
            cursor: 0,
            line: 1,
            column: 0,
            frame: Self {
                source: String::new(),
                scratch,
                show_result,
                stops: BTreeSet::new(),
            },
        };
        writer.block(&program.stmts);
        writer.copy_to(text.len() as u32);
        writer.push("\n");
        writer.stop();
        Some(writer.frame)
    }

    pub fn fallthrough(&self, line: u32) -> bool {
        self.stops.last().is_some_and(|(last, _)| *last == line)
    }

    pub fn contains(&self, line: u32, column: u32) -> bool {
        self.stops.contains(&(line, column))
    }
}

struct Writer<'a> {
    text: &'a str,
    cursor: usize,
    line: u32,
    column: u32,
    frame: FinalFrame,
}

impl Writer<'_> {
    fn push(&mut self, part: &str) {
        self.frame.source.push_str(part);
        for c in part.chars() {
            if c == '\n' {
                self.line += 1;
                self.column = 0;
            } else {
                self.column += 1;
            }
        }
    }

    fn copy_to(&mut self, end: u32) {
        self.push(&self.text[self.cursor..end as usize]);
        self.cursor = end as usize;
    }

    fn stop(&mut self) {
        self.frame.stops.insert((self.line, self.column));
        self.push("debug");
    }

    fn block(&mut self, body: &[Stmt]) {
        for stmt in body {
            match &stmt.kind {
                StmtKind::Return { value, otherwise } => {
                    self.return_stmt(&stmt.span, value.is_some(), otherwise.as_ref(), false)
                }
                StmtKind::If { arms, else_body } => {
                    for (_, body) in arms {
                        self.block(body);
                    }
                    if let Some(body) = else_body {
                        self.block(body);
                    }
                }
                StmtKind::LoopCond { body, .. }
                | StmtKind::LoopValue { body, .. }
                | StmtKind::LoopKeyValue { body, .. }
                | StmtKind::Multi { body, .. } => self.block(body),
                StmtKind::Assign { otherwise, .. } | StmtKind::Expr { otherwise, .. } => {
                    self.otherwise(otherwise.as_ref())
                }
                // Functions, handlers and monitors have their own return scope.
                _ => {}
            }
        }
    }

    fn otherwise(&mut self, clause: Option<&Otherwise>) {
        let Some(clause) = clause else { return };
        match &clause.fallback {
            Fallback::Return {
                span,
                value,
                otherwise,
            } => self.return_stmt(span, value.is_some(), otherwise.as_deref(), true),
            Fallback::Block { body, .. } => self.block(body),
            Fallback::Value { otherwise, .. } => self.otherwise(otherwise.as_deref()),
            _ => {}
        }
    }

    fn return_stmt(&mut self, span: &Span, value: bool, other: Option<&Otherwise>, fallback: bool) {
        self.copy_to(span.start);
        self.cursor += "return".len();
        if fallback {
            self.push("do ");
        }
        self.push(&format!("{}=", self.frame.scratch));
        if !value {
            self.push("{}");
        }
        self.otherwise(other);
        self.copy_to(span.end);
        self.push(";");
        self.stop();
        self.push(&format!(";return {}", self.frame.scratch));
        if fallback {
            self.push(" end");
        }
    }
}
