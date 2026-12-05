use super::{Editor, Input, Panel};
use crate::execution::Kind;
use crate::file::temporary_file;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use propertee_cli::args::{parse_props, Options};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::mem;
use std::path::{Path, PathBuf};

const HISTORY_LIMIT: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ArgumentField {
    Args,
    ShowShell,
    ResultOnly,
    Props,
}

const FIELDS: [ArgumentField; 4] = [
    ArgumentField::Args,
    ArgumentField::ShowShell,
    ArgumentField::ResultOnly,
    ArgumentField::Props,
];

pub enum ArgumentRow {
    Option(ArgumentField),
    History(usize),
}

// Old records are the exact argument line. Configured launches use four tab-separated fields.
// Both editors accept single-line text, so a literal tab never belongs to a field.
#[derive(Default)]
struct SavedLaunch<'a> {
    args: &'a str,
    props: &'a str,
    show_shell: bool,
    result_only: bool,
}

impl<'a> SavedLaunch<'a> {
    fn read(line: &'a str) -> Option<Self> {
        if line.trim_ascii().is_empty() || line.chars().any(|c| c.is_control() && c != '\t') {
            return None;
        }
        if !line.contains('\t') {
            return Some(Self {
                args: line,
                ..Self::default()
            });
        }
        let mut fields = line.split('\t');
        let (show, result, props, args) = (
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
        );
        if fields.next().is_some()
            || !matches!(show, "" | "--show-shell")
            || !matches!(result, "" | "--result-only")
        {
            return None;
        }
        Some(Self {
            args,
            props,
            show_shell: !show.is_empty(),
            result_only: !result.is_empty(),
        })
    }

    fn record(&self) -> String {
        if !self.show_shell && !self.result_only && self.props.is_empty() {
            return self.args.to_owned();
        }
        let show = if self.show_shell { "--show-shell" } else { "" };
        let result = if self.result_only {
            "--result-only"
        } else {
            ""
        };
        format!("{show}\t{result}\t{}\t{}", self.props, self.args)
    }

    fn label(&self) -> String {
        let mut options = Vec::new();
        if self.show_shell {
            options.push("--show-shell".to_owned());
        }
        if self.result_only {
            options.push("--result-only".to_owned());
        }
        if !self.props.is_empty() {
            options.push(format!("-p {}", self.props));
        }
        if options.is_empty() {
            self.args.to_owned()
        } else {
            format!("[{}] {}", options.join(" "), self.args)
        }
    }
}

#[derive(Default)]
pub struct LaunchFields {
    pub args: Input,
    pub props: Input,
    pub show_shell: bool,
    pub result_only: bool,
}

impl LaunchFields {
    fn saved(&self) -> SavedLaunch<'_> {
        SavedLaunch {
            args: &self.args.value,
            props: if self.props.value.trim_ascii().is_empty() {
                ""
            } else {
                &self.props.value
            },
            show_shell: self.show_shell,
            result_only: self.result_only,
        }
    }
}

impl From<SavedLaunch<'_>> for LaunchFields {
    fn from(saved: SavedLaunch<'_>) -> Self {
        Self {
            args: Input::from(saved.args.to_owned()),
            props: Input::from(saved.props.to_owned()),
            show_shell: saved.show_shell,
            result_only: saved.result_only,
        }
    }
}

pub struct ArgumentPrompt {
    pub kind: Kind,
    pub selected: Option<usize>,
    pub field: ArgumentField,
    pub values: LaunchFields,
    draft: LaunchFields,
}

impl ArgumentPrompt {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            selected: None,
            field: ArgumentField::Args,
            values: LaunchFields::default(),
            draft: LaunchFields::default(),
        }
    }

    pub fn row_at(&self, count: usize, height: usize, row: usize) -> Option<ArgumentRow> {
        let controls = 3.min(height);
        let rows = 5.min(height - controls).min(count);
        let offset = row.checked_sub(height - rows - controls)?;
        if offset < controls {
            // On a short terminal, keep the active option visible.
            let first = (self.field as usize + 1).saturating_sub(controls).max(1);
            return Some(ArgumentRow::Option(FIELDS[first + offset]));
        }
        let end = self.selected.map_or(count, |i| count.min(i + rows));
        (row < height).then(|| ArgumentRow::History(end - rows + offset - controls))
    }

    pub fn history_label(line: &str) -> String {
        SavedLaunch::read(line).map_or_else(String::new, |saved| saved.label())
    }

    pub fn option_label(&self, field: ArgumentField) -> String {
        let (name, enabled) = match field {
            ArgumentField::ShowShell => ("--show-shell", self.values.show_shell),
            ArgumentField::ResultOnly => ("--result-only", self.values.result_only),
            ArgumentField::Props => return format!("-p JSON: {}", self.values.props.value),
            ArgumentField::Args => return self.values.args.value.clone(),
        };
        format!("[{}] {name}", if enabled { 'x' } else { ' ' })
    }

    fn input_mut(&mut self) -> Option<&mut Input> {
        match self.field {
            ArgumentField::Args => Some(&mut self.values.args),
            ArgumentField::Props => Some(&mut self.values.props),
            _ => None,
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Some(input) = self.input_mut() {
            input.insert(&text.replace("\r\n", " ").replace(['\n', '\r', '\t'], " "));
        }
    }

    fn toggle(&mut self) {
        match self.field {
            ArgumentField::ShowShell => self.values.show_shell = !self.values.show_shell,
            ArgumentField::ResultOnly => self.values.result_only = !self.values.result_only,
            _ => {}
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent, entries: &[String]) {
        match key.code {
            KeyCode::Up | KeyCode::Down => self.navigate(key.code == KeyCode::Up, entries),
            KeyCode::Tab | KeyCode::BackTab => {
                let back =
                    key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT);
                let step = if back { FIELDS.len() - 1 } else { 1 };
                self.field = FIELDS[(self.field as usize + step) % FIELDS.len()];
            }
            _ => {
                if let Some(input) = self.input_mut() {
                    input.edit(key);
                } else if key.code == KeyCode::Char(' ') && key.modifiers.is_empty() {
                    self.toggle();
                }
            }
        }
    }

    fn navigate(&mut self, older: bool, entries: &[String]) {
        let position = self.selected.unwrap_or(entries.len());
        let next = if older {
            position.saturating_sub(1)
        } else {
            (position + 1).min(entries.len())
        };
        if next != position {
            self.select((next < entries.len()).then_some(next), entries);
        }
    }

    fn select(&mut self, index: Option<usize>, entries: &[String]) {
        if self.selected.is_none() {
            self.draft = mem::take(&mut self.values);
        }
        self.values = match index {
            Some(i) => SavedLaunch::read(&entries[i])
                .expect("validated history entry")
                .into(),
            None => mem::take(&mut self.draft),
        };
        self.selected = index;
    }
}

impl Editor {
    pub(super) fn prompt_arguments(&mut self, kind: Kind) {
        self.reset_pending_input();
        if let Err(e) = self.argument_history.refresh() {
            self.message = format!("Cannot load argument history: {e}");
        }
        self.panel = Panel::Arguments(ArgumentPrompt::new(kind));
    }

    pub(super) fn submit_arguments(&mut self, mut prompt: ArgumentPrompt) {
        let saved = prompt.values.saved();
        if self.runtime.is_some()
            && prompt.kind == Kind::Debug
            && (saved.show_shell || saved.result_only)
        {
            self.message =
                "External debugger: turn off --show-shell and --result-only, or run with Ctrl+F7"
                    .into();
            prompt.field = if saved.show_shell {
                ArgumentField::ShowShell
            } else {
                ArgumentField::ResultOnly
            };
            self.panel = Panel::Arguments(prompt);
            return;
        }
        let Some(args) = shlex::split(saved.args) else {
            self.message =
                "Unclosed quote or trailing backslash. Edit the arguments and press Enter.".into();
            prompt.field = ArgumentField::Args;
            self.panel = Panel::Arguments(prompt);
            return;
        };
        let props = if saved.props.is_empty() {
            Default::default()
        } else {
            match parse_props(saved.props) {
                Ok(props) => props,
                Err(error) => {
                    self.message = error;
                    prompt.field = ArgumentField::Props;
                    self.panel = Panel::Arguments(prompt);
                    return;
                }
            }
        };
        let record =
            (!args.is_empty() || saved.show_shell || saved.result_only || !saved.props.is_empty())
                .then(|| saved.record());
        self.launch(
            prompt.kind,
            Options {
                script_args: args,
                props,
                show_shell: saved.show_shell,
                result_only: saved.result_only,
                ..Options::default()
            },
        );
        let Some(record) = record else {
            return;
        };
        if let Err(e) = self.argument_history.record(&record) {
            if !self.message.is_empty() {
                self.message.push_str("   ");
            }
            self.message
                .push_str(&format!("History kept in this session: {e}"));
        }
    }

    pub fn select_argument_at(&mut self, row: usize, height: usize, args_row: bool) -> bool {
        let doc = &mut self.tabs[self.active];
        let Panel::Arguments(prompt) = &mut doc.panel else {
            return false;
        };
        let entries = &self.argument_history.entries;
        if args_row {
            prompt.field = ArgumentField::Args;
        } else {
            match prompt.row_at(entries.len(), height, row) {
                Some(ArgumentRow::Option(field)) => {
                    prompt.field = field;
                    prompt.toggle();
                }
                Some(ArgumentRow::History(i)) => {
                    prompt.select(Some(i), entries);
                    prompt.field = ArgumentField::Args;
                }
                None => return false,
            }
        }
        doc.message.clear();
        true
    }
}

#[derive(Default)]
pub struct ArgumentHistory {
    path: Option<PathBuf>,
    pub entries: Vec<String>, // oldest first
    pending: Vec<String>,     // retry submissions that could only be kept in memory
}

impl ArgumentHistory {
    pub(super) fn user() -> Self {
        let directory = |var: &str| {
            std::env::var_os(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let state = directory("XDG_STATE_HOME")
            .or_else(|| directory("HOME").map(|p| p.join(".local/state")));
        Self {
            path: state.map(|p| p.join("flatcode/run-args.history")),
            ..Self::default()
        }
    }

    pub(super) fn refresh(&mut self) -> io::Result<()> {
        if let Some(path) = &self.path {
            self.entries = self.merged(path)?;
        }
        Ok(())
    }

    fn merged(&self, path: &Path) -> io::Result<Vec<String>> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let mut entries = Vec::new();
        for line in text.lines().chain(self.pending.iter().map(String::as_str)) {
            if SavedLaunch::read(line).is_some() {
                remember(&mut entries, line);
            }
        }
        Ok(entries)
    }

    pub(super) fn record(&mut self, line: &str) -> io::Result<()> {
        remember(&mut self.entries, line);
        remember(&mut self.pending, line);
        let path = self
            .path
            .as_deref()
            .ok_or_else(|| io::Error::other("no user state directory"))?;
        let directory = path.parent().expect("history file has a parent");
        fs::create_dir_all(directory)?;
        // The lock survives the atomic replacement, so separate editors keep each other's entries.
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(path.with_extension("lock"))?;
        lock.lock()?;
        let entries = self.merged(path)?;
        let (temp, mut file) = temporary_file(directory, true)?;
        let result = (|| {
            for entry in &entries {
                writeln!(file, "{entry}")?;
            }
            file.sync_all()?;
            fs::rename(&temp, path)
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(temp);
            return Err(e);
        }
        self.entries = entries;
        self.pending.clear();
        Ok(())
    }
}

fn remember(entries: &mut Vec<String>, line: &str) {
    entries.retain(|entry| entry != line);
    if entries.len() == HISTORY_LIMIT {
        entries.remove(0);
    }
    entries.push(line.to_owned());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Scratch;

    #[test]
    fn simultaneous_editors_keep_the_latest_distinct_argument_lines() {
        let dir = Scratch::new();
        let path = dir.path("run-args.history");
        let history = || ArgumentHistory {
            path: Some(path.clone()),
            ..Default::default()
        };
        let old = (0..HISTORY_LIMIT)
            .map(|i| format!("arg-{i}\n"))
            .collect::<String>();
        fs::write(&path, old).unwrap();
        let mut first = history();
        let mut second = history();
        first.refresh().unwrap();
        second.refresh().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| first.record("one").unwrap());
            scope.spawn(|| second.record("two").unwrap());
        });
        first.record("arg-3").unwrap();
        let mut reopened = history();
        reopened.refresh().unwrap();
        let entries = reopened.entries;
        assert_eq!(entries.len(), HISTORY_LIMIT);
        assert_eq!(entries.first().unwrap(), "arg-2");
        assert!(entries.iter().any(|v| v == "one") && entries.iter().any(|v| v == "two"));
        assert_eq!(entries.last().unwrap(), "arg-3");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn unavailable_storage_keeps_arguments_in_memory_and_retries_them() {
        let dir = Scratch::new();
        let parent = dir.path("state");
        fs::write(&parent, "").unwrap();
        let path = parent.join("run-args.history");
        let mut history = ArgumentHistory {
            path: Some(path.clone()),
            ..Default::default()
        };
        assert!(history.record("first").is_err());
        assert_eq!(history.entries, ["first"]);
        fs::remove_file(&parent).unwrap();
        fs::create_dir(&parent).unwrap();
        fs::write(&path, "other\n").unwrap();
        history.refresh().unwrap();
        assert_eq!(history.entries, ["other", "first"]);
        history.record("last").unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "other\nfirst\nlast\n");
    }
}
