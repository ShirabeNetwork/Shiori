//! Optional indexes into the original file. Neither stores a parsed value.
use crate::{Assignment, Editor, ReadAt};
use std::collections::HashMap;
use std::io;
use std::ops::{ControlFlow, Range};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// One-based line of the assignment key.
    pub line: u64,
    /// Original byte range of the entire value, excluding trailing comments.
    pub value: Range<u64>,
}

/// Distinct header/key spellings are stored once. Repeated assignments
/// use a contiguous vector in file order. Rebuild after replacing the source.
#[derive(Debug, Default)]
pub struct ValueIndex {
    names: HashMap<String, HashMap<String, Vec<Location>>>,
    count: usize,
}

impl ValueIndex {
    /// Number of indexed assignments, including repeated occurrences.
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn locations(&self, header: &str, key: &str) -> &[Location] {
        self.names
            .get(header)
            .and_then(|table| table.get(key))
            .map_or(&[], Vec::as_slice)
    }

    /// The occurrence number is zero-based among matching assignments.
    pub fn get(&self, header: &str, key: &str, occurrence: usize) -> Option<&Location> {
        self.locations(header, key).get(occurrence)
    }
}

impl<S: ReadAt> Editor<S> {
    /// Select which literal header/key pairs to index in a single scan.
    /// The result is independent of later edits to the pending plan.
    pub fn index(&self, mut select: impl FnMut(&str, &str) -> bool) -> io::Result<ValueIndex> {
        let mut index = ValueIndex::default();
        self.scan(|a| {
            if select(a.header, a.key) {
                let table = match index.names.get_mut(a.header) {
                    Some(t) => t,
                    None => index.names.entry(a.header.to_owned()).or_default(),
                };
                let slots = match table.get_mut(a.key) {
                    Some(v) => v,
                    None => table.entry(a.key.to_owned()).or_default(),
                };
                slots.push(Location {
                    line: a.line,
                    value: a.value,
                });
                index.count += 1;
            }
            ControlFlow::Continue(())
        })?;
        self.unchanged()?;
        Ok(index)
    }

    /// Index only selected one-based assignment lines. Continuation lines
    /// inside a string, array or inline table do not name new assignments.
    pub fn index_lines(
        &self,
        mut select: impl FnMut(&Assignment<'_>) -> bool,
    ) -> io::Result<HashMap<u64, Range<u64>>> {
        let mut lines = HashMap::new();
        self.scan(|a| {
            if select(&a) {
                lines.insert(a.line, a.value);
            }
            ControlFlow::Continue(())
        })?;
        self.unchanged()?;
        Ok(lines)
    }
}
