//! The bundled interpreter and DAP publish the same per-thread progress.
//! Keep only the latest value between screen refreshes, outside the output queue.
use propertee_core::interp::{ThreadEnd, ThreadInfo, ThreadObserver};
use propertee_core::value::{format, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Range;
use std::sync::{Arc, Mutex};

const RECENT_WORKERS: usize = 64;
const MAIN: u32 = 1;

#[derive(Clone)]
pub(crate) struct WorkerProgress {
    pub id: u32,
    pub key: String,
    pub message: String,
    pub ended: bool,
}

#[derive(Default)]
pub(crate) struct Snapshot {
    pub main: Option<String>,
    pub workers: Vec<Arc<WorkerProgress>>,
}

impl super::Execution {
    pub fn progress_height(&self, pane_rows: usize) -> usize {
        // Reserve the title and at least half the body for the actual output.
        let count = usize::from(self.progress.main.is_some()) + self.progress.workers.len();
        count.min(pane_rows.saturating_sub(1) / 2)
    }

    pub fn visible_workers(&self, pane_rows: usize) -> Range<usize> {
        let count = self
            .progress_height(pane_rows)
            .saturating_sub(usize::from(self.progress.main.is_some()));
        let first = self
            .progress_scroll
            .min(self.progress.workers.len() - count);
        first..first + count
    }

    pub fn scroll_progress(&mut self, delta: isize, pane_rows: usize) -> bool {
        let visible = self.visible_workers(pane_rows);
        if visible.is_empty() {
            return false;
        }
        self.progress_scroll = visible
            .start
            .saturating_add_signed(delta)
            .min(self.progress.workers.len() - visible.len());
        self.progress_scroll != visible.start
    }
}

#[derive(Default)]
struct State {
    main: Option<String>,
    // The bundled observer announces keys before the first PROGRESS call.
    keys: HashMap<u32, String>,
    running: BTreeMap<u32, Arc<WorkerProgress>>,
    recent: VecDeque<Arc<WorkerProgress>>,
    changed: bool,
}

#[derive(Default)]
pub(super) struct Progress(Mutex<State>);

fn line(value: &str) -> String {
    let value = super::clipped(value);
    if value.chars().any(char::is_control) {
        crate::clipboard::source_text(&value, 0..value.len()).replace(['\n', '\r', '\t'], " ")
    } else {
        value
    }
}

impl State {
    fn report(&mut self, id: u32, key: Option<&str>, message: String) {
        if id == MAIN {
            if self.main.as_ref() == Some(&message) {
                return;
            }
            self.main = Some(message);
        } else if let Some(row) = self.running.get_mut(&id) {
            if row.message == message {
                return;
            }
            Arc::make_mut(row).message = message;
        } else {
            let Some(key) = key.map(line).or_else(|| self.keys.remove(&id)) else {
                return; // Ignore late DAP updates after progressEnd.
            };
            self.running.insert(
                id,
                Arc::new(WorkerProgress {
                    id,
                    key,
                    message,
                    ended: false,
                }),
            );
        }
        self.changed = true;
    }

    fn retire(&mut self, mut row: Arc<WorkerProgress>) {
        Arc::make_mut(&mut row).ended = true;
        self.recent.push_front(row);
        self.recent.truncate(RECENT_WORKERS);
        self.changed = true;
    }
}

impl Progress {
    pub(super) fn start(&self, id: u32, title: &str, message: &str) {
        let value = line(message);
        self.0.lock().unwrap().report(id, Some(title), value);
    }

    pub(super) fn update(&self, id: u32, message: &str) {
        let value = line(message);
        self.0.lock().unwrap().report(id, None, value);
    }

    pub(super) fn end(&self, id: u32) {
        let mut state = self.0.lock().unwrap();
        state.keys.remove(&id);
        if let Some(row) = state.running.remove(&id) {
            state.retire(row);
        }
        // The Output header already indicates the main thread's final state.
    }

    pub(super) fn finish(&self) {
        let mut state = self.0.lock().unwrap();
        state.keys.clear();
        for row in std::mem::take(&mut state.running).into_values() {
            state.retire(row);
        }
    }

    pub(super) fn snapshot(&self) -> Option<Snapshot> {
        let mut state = self.0.lock().unwrap();
        if !std::mem::take(&mut state.changed) {
            return None;
        }
        Some(Snapshot {
            main: state.main.clone(),
            workers: state
                .running
                .values()
                .chain(&state.recent)
                .cloned()
                .collect(),
        })
    }
}

// Core IDs start at zero. Use the same one-based IDs as ProperTee's DAP adapter.
impl ThreadObserver for Progress {
    fn created(&self, thread: &ThreadInfo) {
        self.0
            .lock()
            .unwrap()
            .keys
            .insert(thread.id as u32 + 1, line(&thread.key));
    }

    fn progress(&self, id: i32, value: &Value) {
        let message = format::display(value).unwrap_or_else(|e| e.message);
        self.update(id as u32 + 1, &message);
    }

    fn ended(&self, id: i32, _: &ThreadEnd) {
        self.end(id as u32 + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rapid_reports_replace_one_another_and_cannot_inject_terminal_controls() {
        let progress = Progress::default();
        for n in 0..10_000 {
            progress.progress(0, &Value::Int(n));
        }
        assert_eq!(progress.snapshot().unwrap().main.as_deref(), Some("9999"));
        progress.update(MAIN, "9999");
        assert!(progress.snapshot().is_none());
        progress.start(
            2,
            "복사\n작업",
            "\x1b[31m첫째\x1b[0m\n둘째\x1b]52;c;ZXZpbA==\x07",
        );
        let current = progress.snapshot().unwrap();
        assert_eq!(current.workers[0].key, "복사 작업");
        assert_eq!(current.workers[0].message, "첫째 둘째");
    }

    #[test]
    fn finished_history_is_bounded_and_never_evicts_active_workers() {
        let progress = Progress::default();
        progress.start(2, "copy", "waiting");
        for id in 3..=100 {
            progress.start(id, "copy", "complete");
            progress.end(id);
            progress.update(id, "late");
        }
        let snapshot = progress.snapshot().unwrap();
        assert!(snapshot.main.is_none());
        assert_eq!(snapshot.workers.len(), RECENT_WORKERS + 1);
        assert_eq!(snapshot.workers[0].id, 2);
        assert!(!snapshot.workers[0].ended);
        assert_eq!(snapshot.workers[1].id, 100);
        assert_eq!(snapshot.workers[1].message, "complete");
        progress.finish();
        let final_rows = progress.snapshot().unwrap().workers;
        assert_eq!(final_rows.len(), RECENT_WORKERS);
        assert!(final_rows.iter().all(|r| r.ended));
        assert_eq!(final_rows[0].id, 2);
    }
}
