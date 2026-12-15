//! Reedline decodes vi keys. Flatcode applies the resulting commands to its document.
//! Keeping counts outside the parser lets one counted edit share a register and undo record.

use super::{printable, Clipboard, Document, Editor, Mode, PromptKind};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use reedline::{
    Direction, EditCommand, EditMode, Granularity, MotionTarget, PromptEditMode, PromptViMode,
    ReedlineEvent, Vi, WordEdge,
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operator {
    Yank,
    Delete,
    Change,
}

#[derive(Default)]
struct Prefix {
    before: Option<usize>,
    after: Option<usize>,
    keys: String,
}

impl Prefix {
    fn digit(&mut self, c: char) -> bool {
        let Some(digit) = c.to_digit(10) else {
            return false;
        };
        let count = match self.keys.as_str() {
            "" => &mut self.before,
            "d" | "c" | "y" => &mut self.after,
            _ => return false, // A digit after f, t or r is the literal argument.
        };
        if digit == 0 && count.is_none() {
            return false;
        }
        *count = Some(
            count
                .unwrap_or(0)
                .saturating_mul(10)
                .saturating_add(digit as usize),
        );
        true
    }

    fn count(&self) -> Option<usize> {
        self.before.or(self.after).map(|_| {
            self.before
                .unwrap_or(1)
                .saturating_mul(self.after.unwrap_or(1))
        })
    }

    // Reedline reports None both for incomplete and invalid sequences. Only
    // retain a visible prefix while another key could complete it.
    fn pending(&self) -> bool {
        if let Some(rest) = self.keys.strip_prefix(['c', 'd', 'y']) {
            matches!(rest, "" | "i" | "a" | "g" | "f" | "F" | "t" | "T")
        } else {
            matches!(self.keys.as_str(), "g" | "r" | "f" | "F" | "t" | "T")
        }
    }
}

impl std::fmt::Display for Prefix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(n) = self.before {
            write!(f, "{n}")?;
        }
        let mut keys = self.keys.chars();
        if let Some(op) = keys.next() {
            write!(f, "{op}")?;
        }
        if let Some(n) = self.after {
            write!(f, "{n}")?;
        }
        f.write_str(keys.as_str())
    }
}

pub(super) struct ViInput {
    parser: Vi,
    prefix: Prefix,
}

impl ViInput {
    pub(super) fn new(mode: Mode) -> Self {
        let mut input = Self {
            parser: Vi::default(),
            prefix: Prefix::default(),
        };
        input.reset(mode);
        input
    }

    pub(super) fn reset(&mut self, mode: Mode) {
        self.prefix = Prefix::default();
        let mode = match mode {
            Mode::ViVisual => PromptViMode::Visual,
            Mode::ViInsert => PromptViMode::Insert,
            _ => PromptViMode::Normal,
        };
        self.parser
            .handle_mode_specific_event(ReedlineEvent::SwitchMode(PromptEditMode::Vi(mode)));
    }

    fn mode(&self) -> Mode {
        match self.parser.edit_mode() {
            PromptEditMode::Vi(PromptViMode::Insert) => Mode::ViInsert,
            PromptEditMode::Vi(PromptViMode::Visual) => Mode::ViVisual,
            _ => Mode::ViNormal,
        }
    }
}

impl Document {
    pub(super) fn finish_visual(&mut self, keep_selection: bool) {
        if self.mode == Mode::ViVisual {
            self.buffer.end_inclusive_selection(keep_selection);
            self.mode = Mode::ViNormal;
            self.vi.reset(self.mode);
        }
    }

    fn vi_vertical(&mut self, down: bool, count: Option<usize>) {
        let n = count.unwrap_or(1).min(self.buffer.rows()) as isize;
        self.buffer
            .vertical(if down { n } else { -n }, self.mode == Mode::ViVisual);
        if self.mode == Mode::ViVisual {
            self.buffer.clamp_vi();
        }
    }

    fn vi_move(&mut self, target: MotionTarget, count: Option<usize>) {
        if let Some(at) =
            self.buffer
                .vi_target(target, count, self.vi.prefix.keys.ends_with([';', ',']))
        {
            self.buffer.go(at, self.mode == Mode::ViVisual);
            if self.mode == Mode::ViVisual {
                self.buffer.clamp_vi();
            }
        }
    }

    fn reset_vi(&mut self) {
        self.vi.reset(self.mode);
    }
}

impl Editor {
    pub(super) fn vi_key(&mut self, mut key: KeyEvent, page: usize) -> bool {
        let old = self.mode;
        if old.vi_command() {
            let count = self.vi.prefix.count();
            let bare = self.vi.prefix.keys.is_empty();
            if bare
                && self.buffer.view.wraps()
                && key.modifiers.is_empty()
                && matches!(key.code, KeyCode::Up | KeyCode::Down)
            {
                let n = count.unwrap_or(1).min(isize::MAX as usize) as isize;
                let delta = if key.code == KeyCode::Up { -n } else { n };
                self.buffer.vertical_screen(delta, old == Mode::ViVisual);
                self.buffer.clamp_vi();
                self.vi.reset(old);
                return true;
            }
            let c = match key.code {
                KeyCode::Char(c) if printable(key) => {
                    Some(if key.modifiers.contains(KeyModifiers::SHIFT) {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    })
                }
                KeyCode::Left if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => {
                    Some('h')
                }
                KeyCode::Right if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => {
                    Some('l')
                }
                KeyCode::Up if key.modifiers.is_empty() => Some('k'),
                KeyCode::Down if key.modifiers.is_empty() => Some('j'),
                KeyCode::Home if old == Mode::ViVisual && key.modifiers.is_empty() => Some('0'),
                KeyCode::End if old == Mode::ViVisual && key.modifiers.is_empty() => Some('$'),
                KeyCode::Enter if key.modifiers.is_empty() => {
                    if bare && count.is_some() {
                        self.vi_move(MotionTarget::BufferEdge(Direction::Forward), count);
                    }
                    self.vi.reset(old);
                    return true;
                }
                KeyCode::Char('r') if key.modifiers == KeyModifiers::CONTROL => {
                    self.finish_visual(false);
                    self.reset_vi();
                    if bare {
                        self.buffer.redo(count.unwrap_or(1));
                    }
                    return true;
                }
                KeyCode::PageUp | KeyCode::PageDown
                    if old == Mode::ViVisual && key.modifiers.is_empty() =>
                {
                    let delta = if key.code == KeyCode::PageUp {
                        -(page as isize)
                    } else {
                        page as isize
                    };
                    self.buffer.vertical_screen(delta, true);
                    self.buffer.clamp_vi();
                    self.vi.reset(old);
                    return true;
                }
                _ => None,
            };
            if let Some(c) = c {
                if self.vi.prefix.digit(c) {
                    self.message = self.vi.prefix.to_string();
                    return true;
                }
                if bare && matches!(c, ':' | '/' | '?' | 'n' | 'N') {
                    self.finish_visual(true);
                    self.reset_vi();
                    match c {
                        ':' => self.prompt(PromptKind::Command, String::new()),
                        '/' | '?' => {
                            self.prompt(PromptKind::Find { forward: c == '/' }, String::new())
                        }
                        _ => {
                            let forward = (c == 'n') == self.search_forward;
                            self.search(forward, false, count.unwrap_or(1));
                        }
                    }
                    return true;
                }
                if bare && c == 'v' && old == Mode::ViVisual {
                    self.finish_visual(false);
                    return true;
                }
                self.vi.prefix.keys.push(c);
                if !matches!(key.code, KeyCode::Char(_)) {
                    key.modifiers = KeyModifiers::NONE;
                }
                key.code = KeyCode::Char(c);
                if c.is_ascii_uppercase() {
                    key.modifiers.insert(KeyModifiers::SHIFT);
                }
            } else if key.code != KeyCode::Esc {
                // Preserve the selected text when leaving vi visual mode for a shortcut.
                self.finish_visual(true);
                self.reset_vi();
                return false;
            }
        } else if !printable(key) && key.code != KeyCode::Esc {
            return false;
        }

        let Ok(raw) = Event::Key(key).try_into() else {
            return true;
        };
        let event = self.vi.parser.parse_event(raw);
        if event == ReedlineEvent::None {
            if self.vi.prefix.pending() {
                self.message = self.vi.prefix.to_string();
            } else {
                self.vi.reset(old);
            }
            return true;
        }
        let revision = self.buffer.revision;
        self.vi_event(event, self.vi.prefix.count());
        let next = self.vi.mode();
        self.vi.prefix = Prefix::default();
        self.mode = next;
        if next == Mode::ViVisual && old != next {
            self.buffer.begin_inclusive_selection();
        } else if old == Mode::ViVisual && next != old {
            self.buffer.end_inclusive_selection(false);
        } else if next == Mode::ViVisual && !self.buffer.has_inclusive_selection() {
            self.finish_visual(false);
        }
        if old.vi_command() && next == Mode::ViInsert {
            if self.buffer.revision != revision {
                self.buffer.continue_typing();
            } else {
                {
                    let b = &mut self.buffer;
                    b.go(b.cursor(), false);
                };
            }
        }
        true
    }

    fn vi_event(&mut self, event: ReedlineEvent, count: Option<usize>) -> bool {
        use ReedlineEvent as E;
        match event {
            E::Multiple(events) => {
                for event in events {
                    self.vi_event(event, count);
                }
            }
            E::UntilFound(events) => return events.into_iter().any(|e| self.vi_event(e, count)),
            E::Edit(commands) => {
                for command in commands {
                    self.vi_edit(command, count);
                }
            }
            E::Up | E::Down => self.vi_vertical(event == E::Down, count),
            E::Esc => {
                let b = &mut self.buffer;
                b.go(b.cursor(), false);
            }
            E::Repaint => {}
            _ => return false, // A history hint or completion menu has no claim on source motions.
        }
        true
    }

    fn vi_range(&mut self, range: Range<usize>, op: Operator) {
        if range.is_empty() {
            if self.vi.mode() == Mode::ViInsert {
                self.buffer.go(range.start, false);
            }
            return;
        }
        // A visual or mouse selection uses the same plain-text copy as Ctrl+C.
        if op == Operator::Yank && self.buffer.selection().as_ref() == Some(&range) {
            self.copy_source_range(range.clone());
        } else {
            self.clipboard = Clipboard::Text(self.buffer.text()[range.clone()].into());
            self.clipboard_pending = false;
        }
        let doc = &mut self.tabs[self.active];
        let b = &mut doc.buffer;
        if op == Operator::Yank {
            if doc.mode == Mode::ViVisual {
                b.go(range.start, false);
            }
            doc.message = "Copied".into();
        } else {
            let at = range.start;
            b.replace(range, "", at);
            doc.message = "Cut".into();
        }
    }

    fn vi_operator(
        &mut self,
        op: Operator,
        target: MotionTarget,
        granularity: Granularity,
        count: Option<usize>,
    ) {
        let b = &self.buffer;
        if matches!(self.vi.prefix.keys.as_str(), "cw" | "cW") {
            let range = b.change_word_range(count.unwrap_or(1), self.vi.prefix.keys == "cW");
            return self.vi_range(range, op);
        }
        let Some(dest) = b.vi_target(target, count, self.vi.prefix.keys.ends_with([';', ',']))
        else {
            self.reset_vi();
            return;
        };
        if granularity == Granularity::LineWise {
            if let Some(range) = b.selection() {
                if self.mode == Mode::ViNormal {
                    return self.vi_range(range, op);
                }
            }
            let (from, to) = (b.row(), b.row_at(dest));
            self.copy_lines(from.min(to), from.abs_diff(to) + 1, op, false);
        } else {
            let at = b.cursor();
            let inclusive = matches!(
                target,
                MotionTarget::Word {
                    edge: WordEdge::End,
                    direction: Direction::Forward,
                    ..
                } | MotionTarget::Find {
                    direction: Direction::Forward,
                    ..
                }
            );
            let end = if inclusive { b.next(dest) } else { dest };
            self.vi_range(at.min(dest)..at.max(end), op);
        }
    }

    fn vi_edit(&mut self, edit: EditCommand, count: Option<usize>) {
        use Direction::*;
        use EditCommand as C;
        use Granularity::CharWise;
        use MotionTarget as T;
        let n = count.unwrap_or(1);
        match edit {
            C::Move(target) | C::Extend(target) => self.vi_move(target, count),
            C::MoveLeft { .. } | C::MoveRight { .. } => self.vi_move(
                T::Grapheme(if matches!(edit, C::MoveRight { .. }) {
                    Forward
                } else {
                    Backward
                }),
                count,
            ),
            C::MoveLineUp { .. } | C::MoveLineDown { .. } => {
                self.vi_vertical(matches!(edit, C::MoveLineDown { .. }), count)
            }
            C::MoveToLineStart { .. } | C::MoveToLineNonBlankStart { .. } => {
                self.vi_move(T::LineStartNonBlank, count)
            }
            C::MoveToLineEnd { .. } => self.vi_move(T::LineEdge(Forward), count),
            C::Cut {
                target,
                granularity,
            } => self.vi_operator(Operator::Delete, target, granularity, count),
            C::Change {
                target,
                granularity,
            } => self.vi_operator(Operator::Change, target, granularity, count),
            C::Copy {
                target,
                granularity,
            } => self.vi_operator(Operator::Yank, target, granularity, count),
            C::ClearToLineEnd | C::CutToLineEnd => {
                self.vi_operator(Operator::Delete, T::LineEdge(Forward), CharWise, count)
            }
            C::CutFromLineNonBlankStart => {
                self.vi_operator(Operator::Delete, T::LineStartNonBlank, CharWise, count)
            }
            C::CopyFromLineNonBlankStart => {
                self.vi_operator(Operator::Yank, T::LineStartNonBlank, CharWise, count)
            }
            C::CopyLeft | C::CopyRight => self.vi_operator(
                Operator::Yank,
                T::Grapheme(if edit == C::CopyRight {
                    Forward
                } else {
                    Backward
                }),
                CharWise,
                count,
            ),
            C::CutChar | C::Delete | C::Backspace | C::CutCharLeft => {
                if let Some(r) = self.buffer.selection() {
                    self.vi_range(r, Operator::Delete);
                } else {
                    let dir = if matches!(edit, C::CutChar | C::Delete) {
                        Forward
                    } else {
                        Backward
                    };
                    self.vi_operator(Operator::Delete, T::Grapheme(dir), CharWise, count);
                }
            }
            C::CutSelection { granularity } => {
                if let Some(r) = self.buffer.selection() {
                    if granularity == Granularity::LineWise {
                        let first = self.buffer.row_at(r.start);
                        self.copy_lines(
                            first,
                            self.buffer.row_at(r.end - 1) - first + 1,
                            Operator::Delete,
                            false,
                        );
                    } else {
                        self.vi_range(r, Operator::Delete);
                    }
                }
            }
            C::CopySelection => {
                if let Some(r) = self.buffer.selection() {
                    self.vi_range(r, Operator::Yank);
                }
            }
            C::CutTextObject { text_object } | C::CopyTextObject { text_object } => {
                if let Some(r) = self.buffer.vi_text_object(text_object) {
                    let op = if matches!(edit, C::CopyTextObject { .. }) {
                        Operator::Yank
                    } else {
                        Operator::Delete
                    };
                    self.vi_range(r, op);
                } else {
                    self.reset_vi();
                }
            }
            C::SwapCursorAndAnchor => self.buffer.swap_visual_ends(),
            C::PasteCutBufferAfter | C::PasteCutBufferBefore => {
                self.paste_register(n, edit == C::PasteCutBufferBefore)
            }
            C::Undo => self.buffer.undo(n),
            C::InsertChar(c) => self.buffer.type_char(c),
            C::InsertNewlineBelow | C::InsertNewlineAbove => {
                let b = &mut self.buffer;
                let row = b.row();
                if edit == C::InsertNewlineBelow {
                    b.go(b.end(row), false);
                    self.insert_newline();
                } else {
                    let at = b.start(row);
                    let line = b.line(row);
                    let indent = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
                    let value = format!("{indent}{}", b.newline());
                    b.replace(at..at, &value, at + indent.len());
                }
            }
            C::ReplaceChar(c) => {
                let b = &mut self.buffer;
                let range = b
                    .selection()
                    .unwrap_or_else(|| b.cursor()..b.line_chars(true, n));
                if !range.is_empty() {
                    let mut value = String::new();
                    let mut at = range.start;
                    for g in b.text()[range.clone()].graphemes(true) {
                        if matches!(g, "\r" | "\r\n" | "\n") {
                            value.push_str(g);
                        } else {
                            at = range.start + value.len();
                            value.push(c);
                        }
                    }
                    b.replace(range, &value, at);
                }
            }
            C::SwitchcaseChar
            | C::SwitchcaseSelection
            | C::LowercaseSelection
            | C::UppercaseSelection => {
                let b = &mut self.buffer;
                let range = b
                    .selection()
                    .unwrap_or_else(|| b.cursor()..b.line_chars(true, n));
                let s = &b.text()[range.clone()];
                let value = match edit {
                    C::LowercaseSelection => s.to_lowercase(),
                    C::UppercaseSelection => s.to_uppercase(),
                    _ => s
                        .chars()
                        .map(|c| {
                            if c.is_lowercase() {
                                c.to_uppercase().to_string()
                            } else {
                                c.to_lowercase().to_string()
                            }
                        })
                        .collect(),
                };
                let at = if edit == C::SwitchcaseChar {
                    range.start + value.len()
                } else {
                    range.start
                };
                b.replace(range, &value, at);
            }
            _ => {}
        }
    }
}
