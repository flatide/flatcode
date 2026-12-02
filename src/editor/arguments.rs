use super::{Editor, Input, Panel, PromptKind};
use crate::execution::Kind;
use crate::file::temporary_file;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::mem;
use std::path::{Path, PathBuf};

const HISTORY_LIMIT: usize = 50;

pub struct ArgumentPrompt {
    pub kind: Kind,
    pub selected: Option<usize>,
    draft: Input,
}

impl ArgumentPrompt {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            selected: None,
            draft: Input::default(),
        }
    }

    pub fn entry_at(&self, count: usize, height: usize, row: usize) -> Option<usize> {
        let rows = 5.min(height).min(count);
        let offset = row.checked_sub(height - rows)?;
        let end = self.selected.map_or(count, |i| count.min(i + rows));
        (offset < rows).then(|| end - rows + offset)
    }

    pub(super) fn navigate(&mut self, older: bool, entries: &[String], input: &mut Input) {
        let position = self.selected.unwrap_or(entries.len());
        let next = if older {
            position.saturating_sub(1)
        } else {
            (position + 1).min(entries.len())
        };
        if next != position {
            self.select((next < entries.len()).then_some(next), entries, input);
        }
    }

    fn select(&mut self, index: Option<usize>, entries: &[String], input: &mut Input) {
        if self.selected.is_none() {
            self.draft = mem::take(input);
        }
        *input = match index {
            Some(i) => Input::from(entries[i].clone()),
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
        self.prompt(
            PromptKind::Arguments(ArgumentPrompt::new(kind)),
            String::new(),
        );
    }

    pub(super) fn submit_arguments(&mut self, prompt: ArgumentPrompt, input: Input) {
        let Some(args) = shlex::split(&input.value) else {
            self.message =
                "Unclosed quote or trailing backslash. Edit the arguments and press Enter.".into();
            self.panel = Panel::Prompt(PromptKind::Arguments(prompt), input);
            return;
        };
        let has_args = !args.is_empty();
        self.launch(prompt.kind, args);
        if !has_args {
            return;
        }
        if let Err(e) = self.argument_history.record(&input.value) {
            if !self.message.is_empty() {
                self.message.push_str("   ");
            }
            self.message
                .push_str(&format!("History kept in this session: {e}"));
        }
    }

    pub fn select_argument_at(&mut self, row: usize, height: usize) -> bool {
        let doc = &mut self.tabs[self.active];
        let Panel::Prompt(PromptKind::Arguments(prompt), input) = &mut doc.panel else {
            return false;
        };
        let entries = &self.argument_history.entries;
        let Some(i) = prompt.entry_at(entries.len(), height, row) else {
            return false;
        };
        prompt.select(Some(i), entries, input);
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
            if !line.trim_ascii().is_empty() && !line.chars().any(char::is_control) {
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
