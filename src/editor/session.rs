use super::{Document, Editor, Mode};
use crate::buffer::{Buffer, BufferView, Side};
use crate::file::{path_key, write_state, ScriptFile};
use std::collections::{BTreeSet, HashMap};
#[cfg(unix)]
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const HEADER: &[u8] = b"flatcode-tabs-v1\0";

// Keep the original tab records intact. Older readers skip @ records, and
// per-tab layout records apply only to the path immediately preceding them.
fn layout_record(bytes: &[u8]) -> Option<(&str, Vec<usize>)> {
    let mut fields = std::str::from_utf8(bytes).ok()?.split_ascii_whitespace();
    let tag = fields.next()?;
    let values = fields.map(str::parse).collect::<Result<_, _>>().ok()?;
    Some((tag, values))
}

fn write_viewport(file: &mut fs::File, view: &BufferView) -> io::Result<()> {
    let pos = view.viewport;
    let scrolled = pos.cursor_when_scrolled == Some(view.cursor());
    write!(
        file,
        " {} {} {} {}\0",
        pos.top,
        pos.left,
        pos.wrap_offset,
        u8::from(scrolled)
    )
}

fn restore_cursor(buffer: &mut Buffer, row: usize, column: usize, mode: Mode) {
    let row = row.min(buffer.rows() - 1);
    buffer.go(buffer.offset_at_column(row, column), false);
    if mode == Mode::ViNormal {
        buffer.clamp_vi();
    }
}

fn restore_viewport(buffer: &mut Buffer, values: &[usize]) {
    let &[top, left, offset, scrolled] = values else {
        return;
    };
    let top = top.min(buffer.rows() - 1);
    let line = buffer.line(top);
    let offset = line.floor_char_boundary(offset.min(line.len()));
    let left = left.min(buffer.column());
    let cursor = buffer.cursor();
    let pos = &mut buffer.view.viewport;
    pos.top = top;
    pos.left = left;
    pos.wrap_offset = offset;
    pos.cursor_when_scrolled = (scrolled == 1).then_some(cursor);
}

fn valid_ratio(n: usize, d: usize) -> bool {
    d != 0 && d <= usize::from(u16::MAX) && n <= d
}

impl Document {
    fn save_layout(&self, file: &mut fs::File) -> io::Result<()> {
        let buffer = &self.buffer;
        file.write_all(b"@view")?;
        write_viewport(file, &buffer.view)?;
        if let Some((n, d)) = self.mirror_divider {
            write!(file, "@mirror {n} {d}\0")?;
        }
        if let Some(focus) = buffer.split_side() {
            let other = buffer.view_on(focus.other());
            let row = buffer.row_at(other.cursor());
            let column = buffer.column_at(other.cursor());
            write!(
                file,
                "@split {} {row} {column}",
                u8::from(focus == Side::Right)
            )?;
            write_viewport(file, other)?;
        }
        Ok(())
    }

    fn restore_layout(&mut self, tag: &str, values: &[usize]) {
        match (tag, values) {
            ("@view", pos) => restore_viewport(&mut self.buffer, pos),
            ("@mirror", &[n, d]) if valid_ratio(n, d) => self.mirror_divider = Some((n, d)),
            ("@split", &[right, row, column, ref pos @ ..]) if right <= 1 && pos.len() == 4 => {
                let focus = if right == 1 { Side::Right } else { Side::Left };
                self.buffer.open_split();
                self.buffer.focus_side(focus.other());
                restore_cursor(&mut self.buffer, row, column, self.mode);
                restore_viewport(&mut self.buffer, pos);
                self.buffer.focus_side(focus);
            }
            _ => {}
        }
    }
}

// NUL-delimited paths use native bytes on Unix and UTF-8 on Windows.
struct SavedTab<'a> {
    active: bool,
    row: usize,
    column: usize,
    path: &'a Path,
}

impl<'a> SavedTab<'a> {
    fn parse(record: &'a [u8]) -> Option<Self> {
        let mut fields = record.splitn(4, |&byte| byte == b'\t');
        let active = match fields.next()? {
            b"1" => true,
            b"0" => false,
            _ => return None,
        };
        let row = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
        let column = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
        #[cfg(unix)]
        let path = Path::new(OsStr::from_bytes(fields.next()?));
        #[cfg(windows)]
        let path = Path::new(std::str::from_utf8(fields.next()?).ok()?);
        path.is_absolute().then_some(Self {
            active,
            row,
            column,
            path,
        })
    }
}

impl Editor {
    fn save_layout(&self, file: &mut fs::File) -> io::Result<()> {
        write!(
            file,
            "@layout {} {} {} {} {} {}\0",
            u8::from(self.file_panes),
            u8::from(self.show_line_numbers),
            u8::from(self.wrap_source),
            // Older versions store separate heights for the terminal and output.
            self.preferred_bottom_rows.unwrap_or_default(),
            self.preferred_bottom_rows.unwrap_or_default(),
            self.preferred_variables_cols.unwrap_or_default()
        )?;

        if self.variables_right {
            file.write_all(b"@variables-right\0")?;
        }

        // A narrow window can show only a subset of the files. Each visible
        // pane count has its own ordered set of divider fractions.
        let counts: BTreeSet<_> = self.file_dividers.keys().map(|&(count, _)| count).collect();
        for count in counts {
            file.write_all(b"@dividers")?;
            for boundary in 1..count {
                let (n, d) = self
                    .file_dividers
                    .get(&(count, boundary))
                    .copied()
                    .unwrap_or((boundary, count));
                write!(file, " {n} {d}")?;
            }
            file.write_all(b"\0")?;
        }
        Ok(())
    }

    fn restore_dividers(&mut self, values: &[usize]) {
        // Reject the whole row on a crossed or invalid divider. The renderer
        // relies on monotonically increasing edges at every terminal width.
        let mut previous = (0, 1);
        let (pairs, remainder) = values.as_chunks::<2>();
        if !remainder.is_empty() || pairs.len() >= usize::from(u16::MAX) {
            return;
        }
        for &[n, d] in pairs {
            if !valid_ratio(n, d) || n * previous.1 < previous.0 * d {
                return;
            }
            previous = (n, d);
        }
        let count = pairs.len() + 1;
        for (i, &[n, d]) in pairs.iter().enumerate() {
            self.file_dividers.insert((count, i + 1), (n, d));
        }
    }

    pub fn save_session(&self, directory: &Path) -> io::Result<()> {
        fs::create_dir_all(directory)?;
        write_state(&directory.join("session"), |file| {
            file.write_all(HEADER)?;
            self.save_layout(file)?;
            for (index, doc) in self.tabs.iter().enumerate() {
                let Some(path) = &doc.file.path else { continue };
                if doc.file.original.is_none() {
                    continue; // A path supplied on the command line but never saved.
                }
                let path = std::path::absolute(path)?;
                let active = u8::from(index == self.active);
                write!(
                    file,
                    "{active}\t{}\t{}\t",
                    doc.buffer.row(),
                    doc.buffer.column()
                )?;
                file.write_all(path.as_os_str().as_encoded_bytes())?;
                file.write_all(b"\0")?;
                doc.save_layout(file)?;
                if index == self.first_file_pane {
                    file.write_all(b"@first\0")?;
                }
                if let Some(diff) = self.diff.as_ref().filter(|d| d.right_tab == index) {
                    write!(file, "@diff {} {} {}\0", diff.cursor, diff.top, diff.column)?;
                }
            }
            Ok(())
        })
    }

    pub fn from_session(mode: Mode, directory: &Path) -> io::Result<Self> {
        let mut editor = Self::new(ScriptFile::default(), mode);
        let data = match fs::read(directory.join("session")) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(editor),
            Err(e) => return Err(e),
        };
        let records = data
            .strip_prefix(HEADER)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid session header"))?;
        let mut seen = HashMap::new();
        let mut tabs: Vec<Document> = Vec::new();
        let mut active = None;
        let mut current: Option<usize> = None;
        let mut comparison = None;
        for record in records.split(|&byte| byte == 0) {
            if record.starts_with(b"@") {
                let Some((tag, values)) = layout_record(record) else {
                    continue;
                };
                match (tag, values.as_slice()) {
                    ("@layout", &[files, numbers, wrap, shell, output, variables]) => {
                        editor.file_panes = files == 1;
                        editor.show_line_numbers = numbers != 0;
                        editor.wrap_source = wrap == 1;
                        let size = |n| (1..=usize::from(u16::MAX)).contains(&n).then_some(n);
                        editor.preferred_bottom_rows = size(output).or_else(|| size(shell));
                        editor.preferred_variables_cols = size(variables);
                    }
                    ("@variables-right", []) => editor.variables_right = true,
                    ("@dividers", ratios) => editor.restore_dividers(ratios),
                    ("@first", []) => editor.first_file_pane = current.unwrap_or_default(),
                    ("@diff", &[cursor, top, column]) => {
                        comparison = current.map(|right| (right, cursor, top, column));
                    }
                    _ => {
                        if let Some(index) = current {
                            tabs[index].restore_layout(tag, &values);
                        }
                    }
                }
                continue;
            }
            current = None;
            let Some(tab) = SavedTab::parse(record) else {
                continue;
            };
            let key = path_key(tab.path);
            if let Some(&index) = seen.get(&key) {
                if tab.active {
                    active = Some(index);
                }
                continue;
            }
            // Missing, unreadable and undecodable files must not block the other tabs.
            let Ok(file) = ScriptFile::open(tab.path.to_owned()) else {
                continue;
            };
            if file.original.is_none() {
                continue;
            }
            let mut doc = Document::new(file, mode);
            restore_cursor(&mut doc.buffer, tab.row, tab.column, mode);
            current = Some(tabs.len());
            if tab.active {
                active = current;
            }
            seen.insert(key, tabs.len());
            tabs.push(doc);
        }
        editor.file_panes &= tabs.len() > 1;
        if !tabs.is_empty() {
            editor.tabs = tabs;
            editor.active = active.unwrap_or_default();
        }
        if let (Some(left), Some((right, cursor, top, column))) = (active, comparison) {
            if left != right {
                editor.show_diff(right);
                if let Some(diff) = &mut editor.diff {
                    diff.cursor = cursor.min(diff.rows.len().saturating_sub(1));
                    diff.top = top.min(diff.cursor);
                    diff.column = column;
                }
            }
        }
        Ok(editor)
    }
}
