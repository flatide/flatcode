use super::{clear_row, display_width, text};
use crate::editor::{BottomTab, Editor};
use crate::execution::{DebugPane, Execution, State};
use crossterm::queue;
use crossterm::style::{Attribute, SetAttribute};
use std::io::{self, Write};
use std::ops::Range;

// The terminal process outlives its tab. The execution retains the debugger's
// scroll focus so closing the terminal returns to the previous debugger view.
pub(super) struct BottomBar {
    pub active: BottomTab,
    tabs: bool,
    variables: bool,
}

impl BottomBar {
    pub fn new(editor: &Editor, width: usize) -> Option<Self> {
        let run = editor.visible_execution();
        let variables =
            run.is_some_and(Execution::has_variables_pane) && editor.variables_width(width) == 0;
        let active = match (editor.visible_shell(), run) {
            (Some(_), _) => BottomTab::Terminal,
            (None, Some(run)) if variables && run.pane == DebugPane::Variables && run.focused => {
                BottomTab::Variables
            }
            (None, Some(_)) => BottomTab::Output,
            (None, None) => return None,
        };
        Some(Self {
            active,
            tabs: run.is_some(),
            variables,
        })
    }

    // Drawing and mouse hit-testing must agree even on narrow terminals.
    fn labels(&self, width: usize) -> impl Iterator<Item = (BottomTab, &'static str)> {
        let [output, terminal, variables] = match width {
            0..17 => ["O", "T", "V"],
            17..29 => ["Out", "Term", "Vars"],
            _ => ["Output", "Terminal", "Variables"],
        };
        let count = if self.tabs {
            2 + usize::from(self.variables)
        } else {
            0
        };
        [
            (BottomTab::Output, output),
            (BottomTab::Terminal, terminal),
            (BottomTab::Variables, variables),
        ]
        .into_iter()
        .take(count)
    }

    pub fn at(&self, width: usize, mut column: usize) -> Option<BottomTab> {
        for (tab, label) in self.labels(width) {
            let cells = label.len() + 2;
            if column < cells {
                return Some(tab);
            }
            column -= cells;
        }
        None
    }

    pub fn draw(
        &self,
        out: &mut impl Write,
        editor: &Editor,
        rows: &Range<usize>,
        width: usize,
    ) -> io::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut header = String::new();
        for (tab, label) in self.labels(width) {
            let active = tab == self.active;
            header.push(if active { '[' } else { ' ' });
            header.push_str(label);
            header.push(if active { ']' } else { ' ' });
        }
        let shell = editor.visible_shell();
        let focus = match shell {
            Some(_) if editor.shell_focused() => "  |  Shell focused",
            Some(_) => "  |  Editor focused",
            None => "",
        };
        let offset = shell.map_or(0, |s| s.screen().display_offset());
        let history = if offset > 0 {
            format!("  ({offset} rows back)")
        } else {
            String::new()
        };
        let limit = width.saturating_sub(focus.len() + history.len());

        if let Some(run) = editor.visible_execution() {
            let status = format!("  {} {}", run.kind.name(), run.state.label());
            if shell.is_none() || header.len() + status.len() <= limit {
                header.push_str(&status);
                if let State::Paused(p) = &run.state {
                    let location = format!(
                        " | {} line {}:{} ({})",
                        p.thread,
                        p.at.line,
                        p.at.column + 1,
                        p.reason
                    );
                    if shell.is_none() || display_width(&header) + display_width(&location) <= limit
                    {
                        header.push_str(&location);
                        if p.at.source != run.entry
                            && (shell.is_none()
                                || display_width(&header) + display_width(&p.at.source) + 3
                                    <= limit)
                        {
                            header.push_str(&format!(" | {}", p.at.source));
                        }
                    }
                }
            }
            if self.active == BottomTab::Output {
                output_status(&mut header, run, rows.len());
            }
        } else {
            header.push_str("Terminal");
        }
        header.push_str(&history);
        header.push_str(focus);
        let hint = match self.active {
            BottomTab::Terminal if editor.shell_focused() => "   Ctrl+G to editor",
            BottomTab::Terminal => "   Ctrl+G to shell",
            BottomTab::Variables => "   Double-click to dock right",
            BottomTab::Output => "   Drag title to resize",
        };
        if display_width(&header) + hint.len() <= width {
            header.push_str(hint);
        }
        clear_row(out, rows.start)?;
        queue!(out, SetAttribute(Attribute::Reverse))?;
        let used = text(out, &header, 0, width)?;
        write!(out, "{:pad$}", "", pad = width - used)
    }
}

fn output_status(header: &mut String, run: &Execution, rows: usize) {
    let workers = run.visible_workers(rows);
    if run.progress_height(rows) == 0 {
        if let Some(main) = &run.progress.main {
            header.push_str(&format!(" | main  {main}"));
        } else if let Some(row) = run.progress.workers.first() {
            header.push_str(&format!(" | T{}  {}  {}", row.id, row.key, row.message));
        }
    }
    if workers.len() < run.progress.workers.len() {
        if workers.is_empty() {
            header.push_str(" | Expand Output for threads");
        } else {
            header.push_str(&format!(
                " | Threads {}-{}/{}  [ ] or wheel",
                workers.start + 1,
                workers.end,
                run.progress.workers.len()
            ));
        }
    }
    if !run.focused {
        header.push_str(if run.active() {
            "   Alt+O Focus   F12 Stop"
        } else {
            "   Alt+O Focus   F12 Close"
        });
    }
    if matches!(run.state, State::Failed(_)) {
        header.push_str("   Click error to jump");
    }
}
