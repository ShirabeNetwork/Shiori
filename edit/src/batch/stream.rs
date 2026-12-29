//! Feed a borrowed decoder without retaining the entire file. A successful
//! callback consumes one batch before its input storage can be reused.
use super::parallel;
use crate::{Editor, ReadAt, invalid, scan::Event};
use memchr::memmem;
use std::io;
use std::ops::ControlFlow;

impl<S: ReadAt> Editor<S> {
    /// Supply original bytes in source order. FULL and borrowed inputs
    /// produce a single call. STREAM accepts a metadata prefix followed by
    /// homogeneous top-level `[[name]]` rows, using at most `limit` bytes of
    /// input plus a header probe. Each callback receives the file offset.
    ///
    /// The prefix plus the first row, and each individual row, must fit in
    /// the limit. Process each batch before returning. Earlier callbacks
    /// cannot be rolled back if a later read or decode fails.
    pub fn for_each_row_batch(
        &self,
        name: &str,
        limit: usize,
        mut visit: impl FnMut(u64, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        if limit == 0 || !super::locate::bare(name) {
            return Err(invalid(
                "expected a bare table name and a positive batch limit",
            ));
        }
        self.unchanged()?;
        if let Some(bytes) = self.as_bytes() {
            visit(0, bytes)?;
            return self.unchanged();
        }
        let marker = format!("\n[[{name}]]");
        let probe = marker.len() - 1;
        let size = self.source_len();
        let capacity = limit
            .saturating_add(probe)
            .min(usize::try_from(size).unwrap_or(usize::MAX));
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(capacity)
            .map_err(io::Error::other)?;
        buffer.resize(capacity, 0);
        let mut offset = 0;
        let mut held = 0;
        loop {
            let n = (size - offset).min(capacity as u64) as usize;
            if held < n {
                self.read_at(offset + held as u64, &mut buffer[held..n])?;
            }
            let last = n <= limit;
            let take = if last && offset == 0 {
                n
            } else {
                boundary(&buffer[..n], name, &marker, last)?
            };
            visit(offset, &buffer[..take])?;
            if last {
                break;
            }
            buffer.copy_within(take..n, 0);
            held = n - take;
            offset += take as u64;
        }
        self.unchanged()
    }
}

// Verify a speculative cut with the same parallel lexical proof used by
// sparse edits. A suffix resembling a header inside a multiline value can
// only be accepted if the preceding fragment is itself complete.
fn boundary(bytes: &[u8], name: &str, marker: &str, last: bool) -> io::Result<usize> {
    let candidate = if last {
        bytes.len()
    } else {
        memmem::rfind(bytes, marker.as_bytes()).map_or(0, |p| p + 1)
    };
    if candidate > 0 && parallel::build(&Editor::from_source(&bytes[..candidate]), name)?.is_some()
    {
        return Ok(candidate);
    }
    // With no proven cut, scan complete lexical constructs and retain the
    // last real header. A truncated final value stays in the next batch.
    let mut cut = None;
    let mut seen = false;
    let mut unsupported = false;
    let part = Editor::from_source(bytes);
    let result = part.range_events(0..part.source_len(), |event| {
        if let Event::Header { raw, line_start } = event {
            if raw == &marker[1..] {
                if seen && line_start as usize <= bytes.len() - (marker.len() - 1) {
                    cut = Some(line_start as usize);
                }
                seen = true;
            } else if seen || raw.starts_with("[[") {
                unsupported = true;
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    });
    if last {
        result?;
        if seen && !unsupported {
            return Ok(bytes.len());
        }
    } else if let Some(cut) = cut {
        return Ok(cut);
    }
    Err(invalid(
        "no complete row batch: increase the limit or use FULL for mixed layouts",
    ))
}
