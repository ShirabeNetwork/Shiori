//! Prove where records start before any of them reaches a callback.
//!
//! `[[name]]` at the start of a line is only a candidate: the same bytes can
//! sit inside a multiline string or, for a name such as `1`, in an array.
//! Everything here decides that question from lexical structure alone, so a
//! wrong guess costs a short rescan and never a decoded or consumed row.
use super::RowsError;
use crate::split::{Cuts, Walk};
use memchr::{memchr, memmem, memmem::Finder};

/// The canonical spelling of the repeated table header.
pub(crate) struct Layout {
    marker: String,
    finder: Finder<'static>,
    /// `[[name]]` is also a valid nested array, so quotes prove nothing.
    ambiguous: bool,
}

impl Layout {
    pub fn new(name: &str) -> Result<Self, RowsError> {
        if !crate::decode::bare(name) {
            return Err(RowsError::layout(
                0,
                "the row table name must be a bare key",
            ));
        }
        let marker = format!("\n[[{name}]]");
        Ok(Self {
            finder: Finder::new(&marker).into_owned(),
            // Every bare key that can also be a TOML value is a number,
            // date or one of these literals. A false positive only costs a walk.
            ambiguous: matches!(name.as_bytes()[0], b'0'..=b'9' | b'-')
                || matches!(name, "true" | "false" | "nan" | "inf"),
            marker,
        })
    }

    pub fn name(&self) -> &str {
        &self.marker[3..self.marker.len() - 2]
    }

    pub fn header(&self) -> &str {
        &self.marker[1..]
    }

    /// First candidate whose header starts in `from..to`. `from` is nonzero.
    fn candidate(&self, bytes: &[u8], from: usize, to: usize) -> Option<usize> {
        let limit = to.saturating_add(self.header().len()).min(bytes.len());
        self.finder
            .find(bytes.get(from - 1..limit)?)
            .map(|n| from + n)
            .filter(|&at| at < to)
    }

    /// Last candidate after the header at `from`.
    pub fn last_candidate(&self, bytes: &[u8], from: usize) -> Option<usize> {
        memmem::rfind(&bytes[from..], self.marker.as_bytes()).map(|n| from + n + 1)
    }

    /// Step over whole strings, comments and brackets from a position known
    /// to be at the top level. Linear in the distance covered. Invalid text
    /// is not reported here, since the fragment still goes to the parser.
    pub fn follow(&self, bytes: &[u8], start: usize, target: usize) -> Walk {
        let header = self.header().as_bytes();
        let (mut at, mut last, mut depth) = (start, start, 0usize);
        let mut line_start = true;
        loop {
            if line_start && depth == 0 && bytes[at..].starts_with(header) {
                if at >= target {
                    return Walk::Boundary(at);
                }
                last = at;
                at += header.len();
            }
            line_start = false;
            let plain =
                |b: &u8| !matches!(b, b'\n' | b'"' | b'\'' | b'#' | b'[' | b']' | b'{' | b'}');
            at += bytes[at..].iter().take_while(|b| plain(b)).count();
            let Some(&b) = bytes.get(at) else {
                return Walk::End(last);
            };
            match b {
                b'"' | b'\'' => at += crate::quoted::skip(&bytes[at..]),
                b'#' => at = memchr(b'\n', &bytes[at..]).map_or(bytes.len(), |n| at + n),
                _ => {
                    line_start = b == b'\n';
                    match b {
                        b'[' | b'{' => depth += 1,
                        b']' | b'}' => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    at += 1;
                }
            }
        }
    }

    /// Same answer as `follow` for a valid document. Without a run of three
    /// quotes no string spans lines, so every candidate is a real header.
    /// Returns `None` if a lexical walk would have to go beyond `reach`.
    fn prove(&self, bytes: &[u8], start: usize, target: usize, reach: usize) -> Option<Walk> {
        if !self.ambiguous {
            let next = self.candidate(bytes, target, bytes.len());
            if !triple_quote(&bytes[start..next.unwrap_or(bytes.len())]) {
                // Without a header at or after `target`, a long tail such as a
                // comment need not be searched again for the last one.
                let limit = target.saturating_add(self.header().len()).min(bytes.len());
                return Some(next.map_or_else(
                    || Walk::End(self.last_candidate(&bytes[..limit], start).unwrap_or(start)),
                    Walk::Boundary,
                ));
            }
        }
        match self.follow(&bytes[..reach], start, target) {
            Walk::End(_) if reach < bytes.len() => None,
            walk => Some(walk),
        }
    }

    /// Divide `bytes[from..]`, which begins with a real header. Each worker
    /// proves one block from its own first candidate. A candidate that turns
    /// out to lie inside the previous record is replaced sequentially. From
    /// such a start a walk can miss every header, so its length is limited.
    pub fn cuts(&self, bytes: &[u8], from: usize, last: bool, block: usize) -> Cuts {
        Cuts::prove(
            bytes.len(),
            from,
            last,
            block,
            |lo, hi| self.candidate(bytes, lo, hi),
            |start, target, reach| self.prove(bytes, start, target, reach),
        )
    }
}

/// Whether three equal quotes occur in a row. Plain byte arithmetic over
/// fixed chunks lets the compiler vectorize it on every target.
fn triple_quote(bytes: &[u8]) -> bool {
    const CHUNK: usize = 1024;
    let mut rest = bytes;
    while rest.len() >= 3 {
        let n = (rest.len() - 2).min(CHUNK);
        let (a, b, c) = (&rest[..n], &rest[1..n + 1], &rest[2..n + 2]);
        let mut hit = false;
        for i in 0..n {
            hit |= (a[i] == b[i]) & (b[i] == c[i]) & ((a[i] == b'"') | (a[i] == b'\''));
        }
        if hit {
            return true;
        }
        rest = &rest[n..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(layout: &Layout, text: &str) -> Vec<usize> {
        let mut found = Vec::new();
        let mut target = 0;
        while let Walk::Boundary(at) = layout.follow(text.as_bytes(), 0, target) {
            found.push(at);
            target = at + 1;
        }
        found
    }

    #[test]
    fn only_top_level_line_starts_are_headers() {
        let layout = Layout::new("r").unwrap();
        for fake in [
            "x = \"\"\"\n[[r]]\n\"\"\"\n",
            "x = '''\n[[r]]\n'''\n",
            "x = \"\"\"\\\"\"\"\\\"\n[[r]]\n\"\"\"\"\"\n",
            "x = '''\n[[r]]\n'''''\n",
            "x = \"\"\"\"a\n[[r]]\n\"\"\"\n",
            "x = [\n'a', # ]\n[[r]]\n]\n",
            "x = { a = [\n[[r]]\n] }\n",
            "x = \"\\\\\" # \"\"\"\ny = '\\' # '''\n [[r]]\n",
            "# '''\nx = \"'''\"\ny = '\"\"\"'\nz = ''\nw = \"\"\n",
            "\"'''\" = 1\r\n'\"\"\"' = 2\r\n",
        ] {
            let text = format!("[[r]]\n{fake}[[r]]\ny = 1\n");
            assert_eq!(headers(&layout, &text), [0, 6 + fake.len()], "{fake:?}");
        }
    }

    #[test]
    fn triple_quotes_are_found_at_every_offset() {
        for n in [
            0, 1, 2, 3, 15, 16, 17, 1022, 1023, 1024, 1025, 1026, 1027, 2100,
        ] {
            let mut bytes = vec![b'x'; n];
            assert!(!triple_quote(&bytes));
            for at in 0..n.saturating_sub(2) {
                for quote in *b"\"'" {
                    bytes[at..at + 3].fill(quote);
                    assert!(triple_quote(&bytes), "{n} {at}");
                    bytes[at + 1] = b' ';
                    assert!(!triple_quote(&bytes), "{n} {at}");
                    bytes[at..at + 3].fill(b'x');
                }
            }
        }
        assert!(!triple_quote(b"''\"\"''\"\""));
    }

    // The parallel proof must agree with one sequential walk for any block
    // size, including records larger than a block and invalid text.
    #[test]
    fn cuts_are_real_headers_for_every_block_size() {
        let rows = [
            "[[r]]\nx = 1\n",
            "[[r]]\ns = '''\n[[r]]\n[[r]]\n'''\n",
            "[[r]]\ns = \"\"\"\n[[r]]\ns = 'a'\n\"\"\"\n",
            "[[r]]\nlong = 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'\n",
            "[[r]]\n[r.sub]\nx = [\n1,\n]\n",
            "[[r]]\n",
        ];
        for name in ["r", "1"] {
            let layout = Layout::new(name).unwrap();
            assert_eq!(layout.ambiguous, name == "1");
            let mut text = "title = 'x'\n".to_owned();
            let from = text.len();
            for i in 0..60 {
                text.push_str(rows[i * 7 % 6]);
                text.push_str(rows[i * i % 5]);
            }
            for tail in ["", "[[r]]\ns = '''\n[[r]]\n", "[[r]]\nx = [\n", "[[r"] {
                let text = format!("{text}{tail}").replace("[[r]]", &format!("[[{name}]]"));
                let real = headers(&layout, &text);
                for block in (1..150).chain([1000, 1 << 20]) {
                    for last in [false, true] {
                        let cuts = layout.cuts(text.as_bytes(), from, last, block);
                        assert_eq!(cuts.starts[0], from);
                        assert!(cuts.starts.is_sorted_by(|a, b| a < b));
                        assert!(cuts.starts.iter().all(|at| real.contains(at)));
                        let end = if last {
                            text.len()
                        } else {
                            *real.last().unwrap()
                        };
                        assert_eq!(cuts.end, end, "block {block}");
                        assert!(cuts.starts.iter().all(|&at| at < end));
                    }
                }
            }
        }
    }

    // From a false start, prose with a lone bracket looks like an array that
    // never closes. Without a limit every block would scan the whole rest.
    #[test]
    fn false_starts_do_not_scan_the_rest_of_the_input() {
        let layout = Layout::new("r").unwrap();
        let row = "[[r]]\ns = '''\n[[r]]\nsee [1\n'''\n";
        let text = row.repeat((1 << 20) / row.len());
        let start = std::time::Instant::now();
        let cuts = layout.cuts(text.as_bytes(), 0, true, 40);
        assert!(cuts.starts.iter().all(|at| at % row.len() == 0));
        assert!(cuts.starts.len() > 20_000);
        // Quadratic work would take minutes.
        assert!(start.elapsed().as_secs() < 20);
    }
}
