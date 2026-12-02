use std::io::{self, Write};

// Rewriting a row can clear the terminal emulator's selection even when the
// text is identical. Keep the drawing commands for each row together so live
// output in another pane leaves selected text alone.
#[derive(Default)]
pub(super) struct Frame {
    bytes: Vec<u8>,
    starts: Vec<usize>,
    cursor_start: usize,
}

impl Frame {
    pub fn begin_row(&mut self) {
        self.starts.push(self.bytes.len());
    }

    pub fn end_rows(&mut self) {
        self.cursor_start = self.bytes.len();
    }

    fn rows(&self) -> impl Iterator<Item = &[u8]> {
        let ends = self
            .starts
            .iter()
            .skip(1)
            .copied()
            .chain([self.cursor_start]);
        self.starts
            .iter()
            .zip(ends)
            .map(|(&start, end)| &self.bytes[start..end])
    }

    pub fn present(&self, out: &mut impl Write, previous: Option<&Self>) -> io::Result<()> {
        if let Some(previous) = previous {
            let prefix_end = self.starts.first().copied().unwrap_or(self.cursor_start);
            out.write_all(&self.bytes[..prefix_end])?;
            let mut old_rows = previous.rows();
            for row in self.rows() {
                if old_rows.next() != Some(row) {
                    out.write_all(row)?;
                }
            }
            out.write_all(&self.bytes[self.cursor_start..])?;
        } else {
            out.write_all(&self.bytes)?;
        }
        out.flush()
    }
}

impl Write for Frame {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
