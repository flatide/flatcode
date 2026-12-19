use super::{Document, Editor, KeyCode, Language, Panel};
use crate::file::Encoding;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FileAction {
    FileType,
    Encoding,
    Decode,
    Format,
    Check,
}

#[derive(Clone, Copy)]
pub struct FileMenu {
    pub selected: usize,
    pub action: FileAction,
}

impl FileMenu {
    pub fn is_encoding(self) -> bool {
        matches!(self.action, FileAction::Encoding | FileAction::Decode)
    }

    pub fn count(self) -> usize {
        if self.is_encoding() {
            Encoding::CHOICES.len()
        } else {
            Language::CHOICES.len()
        }
    }

    pub fn digit(self, index: usize) -> char {
        // File type reserves 0 for automatic detection. Encoding starts at 1.
        char::from(b'0' + u8::from(self.is_encoding()) + index as u8)
    }
}

impl Document {
    fn decode_again(&mut self, encoding: Encoding) {
        match self.file.redecode(self.buffer.text(), encoding) {
            Ok(text) => {
                if text != self.buffer.text() {
                    self.buffer.replace(0..self.buffer.text().len(), text, 0);
                }
                self.message = format!("Decoded as {}", encoding.name());
            }
            Err(error) => self.message = error.to_string(),
        }
    }

    fn set_encoding(&mut self, encoding: Encoding) {
        if matches!(encoding, Encoding::EucKr | Encoding::Cp949) {
            if let Err(error) = encoding.encode(self.buffer.text()) {
                self.message = error.to_string();
                return;
            }
        }
        self.file.encoding = encoding;
        self.message = format!("Save encoding: {}", encoding.name());
    }

    pub(super) fn set_encoding_name(&mut self, name: &str) {
        let normalize = |s: &str| s.replace(['-', '_', ' '], "").to_ascii_lowercase();
        let key = normalize(name);
        if let Some(encoding) = Encoding::CHOICES
            .into_iter()
            .find(|enc| normalize(enc.name()) == key)
        {
            self.set_encoding(encoding);
        } else {
            self.message = format!("Unknown encoding: {name} (use :encoding to choose)");
        }
    }

    fn set_file_type(&mut self, choice: Option<Language>) {
        let previous = self.language();
        self.language_override = choice;
        if previous != self.language() {
            self.configure_language();
        }
    }

    pub(super) fn set_file_type_name(&mut self, name: &str) {
        if name.is_empty() || name.eq_ignore_ascii_case("auto") {
            self.set_file_type(None);
            return;
        }
        let name = match name {
            "tsh" => "tcsh",
            "text" | "plain" => "txt",
            other => other,
        };
        let choice = Language::CHOICES.into_iter().flatten().find(|language| {
            language.name().eq_ignore_ascii_case(name)
                || language.extension().eq_ignore_ascii_case(name)
        });
        if choice.is_some() {
            self.set_file_type(choice);
        } else {
            self.message = format!("Unknown file type: {name} (use :filetype to choose)");
        }
    }
}

impl Editor {
    pub fn request_file_action(&mut self, action: FileAction) {
        if matches!(action, FileAction::Format | FileAction::Check)
            && self.language() != Language::Plain
        {
            self.perform_file_action(action);
            return;
        }
        self.reset_pending_input();
        let selected = if matches!(action, FileAction::Encoding | FileAction::Decode) {
            Encoding::CHOICES
                .iter()
                .position(|&enc| enc == self.file.encoding)
        } else {
            // Enter should accept a usable default when the user asked for a tool.
            let initial = if action == FileAction::FileType {
                self.language_override
            } else {
                Some(Language::ProperTee)
            };
            Language::CHOICES
                .iter()
                .position(|choice| *choice == initial)
        }
        .unwrap_or(0);
        self.panel = Panel::FileMenu(FileMenu { selected, action });
    }

    fn perform_file_action(&mut self, action: FileAction) {
        let doc = &mut self.tabs[self.active];
        match action {
            FileAction::FileType | FileAction::Encoding | FileAction::Decode => {}
            FileAction::Format => {
                // A selection and its first format can precede the next event-loop poll.
                doc.services.connect(
                    &mut self.propertee_lsp,
                    self.runtime.as_deref(),
                    &doc.buffer,
                );
                doc.format();
            }
            FileAction::Check => doc.check_syntax_with(self.runtime.as_deref()),
        }
    }

    pub(super) fn file_menu_key(&mut self, mut prompt: FileMenu, key: KeyCode) {
        let count = prompt.count();
        let selected = prompt.selected;
        let apply = match key {
            KeyCode::Enter => Some(selected),
            KeyCode::Char(c) => (0..count).find(|&i| prompt.digit(i) == c),
            _ => None,
        };
        if let Some(index) = apply {
            match prompt.action {
                FileAction::Encoding => self.set_encoding(Encoding::CHOICES[index]),
                FileAction::Decode => self.decode_again(Encoding::CHOICES[index]),
                _ => {
                    self.set_file_type(Language::CHOICES[index]);
                    self.perform_file_action(prompt.action);
                }
            }
            return;
        }
        match key {
            KeyCode::Esc => return,
            KeyCode::Char('r') if prompt.is_encoding() => {
                prompt.action = if prompt.action == FileAction::Encoding {
                    FileAction::Decode
                } else {
                    FileAction::Encoding
                }
            }
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                prompt.selected = (selected + count - 1) % count
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => {
                prompt.selected = (selected + 1) % count
            }
            _ => {}
        }
        self.panel = Panel::FileMenu(prompt);
    }
}
