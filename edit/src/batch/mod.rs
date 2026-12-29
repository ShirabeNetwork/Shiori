//! Type-directed edits, compiled into a single scan of the original file.
mod locate;
mod parallel;
mod stream;
mod value;

use crate::{Editor, LoadMode, ReadAt, SaveOptions, SaveStats, invalid, source::same_snapshot};
pub(crate) use parallel::RowIndex;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
pub use value::{BatchValue, Date, Datetime};

/// A file-backed document. Each batch opens the current file, stages all
/// requested edits and atomically replaces the file on success.
pub struct Document {
    path: PathBuf,
    options: SaveOptions,
    mode: LoadMode,
    cache: Option<(std::fs::Metadata, RowIndex)>,
}

impl Document {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        if !path.symlink_metadata()?.is_file() {
            return Err(invalid("expected a regular file"));
        }
        Ok(Self {
            path,
            options: SaveOptions::default(),
            mode: LoadMode::default(),
            cache: None,
        })
    }

    /// Create an empty document. Never truncates an existing path.
    pub fn create(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        File::create_new(&path)?;
        Self::open(path)
    }

    /// Select bounded reads (STREAM, the default) or a complete buffer
    /// loaded once per batch (FULL).
    pub fn with_mode(mut self, mode: LoadMode) -> Self {
        self.mode = mode;
        self
    }

    pub fn with_options(mut self, options: SaveOptions) -> Self {
        self.options = options;
        self
    }

    pub fn batch_write(&mut self, build: impl FnOnce(&mut Batch)) -> io::Result<SaveStats> {
        let mut batch = Batch::new();
        build(&mut batch);
        self.apply(batch)
    }

    /// Commit commands prepared separately, including merged worker batches.
    pub fn apply(&mut self, batch: Batch) -> io::Result<SaveStats> {
        let mut editor = Editor::open_with_mode(&self.path, self.mode)?;
        editor.index = self
            .cache
            .take()
            .filter(|(before, _)| same_snapshot(before, &editor.input.before))
            .map(|(_, index)| index);
        editor.stage(batch)?;
        if editor.changes.is_empty() {
            let output_bytes = editor.source_len();
            self.cache = editor.index.map(|index| (editor.input.before, index));
            return Ok(SaveStats {
                output_bytes,
                written_bytes: 0,
                cloned: false,
                tasks: 0,
            });
        }
        let index = editor.index.take();
        let plan = editor.plan()?;
        let stats = plan.save(&self.path, self.options)?;
        // Cache updates are optional and cannot turn a successful rename
        // into an error. Insertions may change the document structure.
        if let Some(mut index) = index
            && editor.changes.iter().all(|c| !c.original.is_empty())
            && index.rebase(&plan)
            && let Ok(after) = self.path.metadata()
        {
            self.cache = Some((after, index));
        }
        Ok(stats)
    }
}

impl<S: ReadAt> Editor<S> {
    /// Stage a batch in original coordinates without saving. The return
    /// value counts requested assignments, not the number of I/O operations.
    pub fn batch(&mut self, build: impl FnOnce(&mut Batch)) -> io::Result<usize> {
        let mut batch = Batch::new();
        build(&mut batch);
        self.stage(batch)
    }

    /// Resolve commands against the original file. Existing patches are
    /// preserved if the new batch fails.
    pub fn stage(&mut self, batch: Batch) -> io::Result<usize> {
        if let Some(e) = batch.error {
            return Err(e);
        }
        let count = batch.requests.len();
        if count == 0 {
            return Ok(0);
        }
        let mut index = self.index.take();
        let changes = locate::resolve(self, batch.requests, &mut index)?;
        self.index = index;
        let before = self.changes.len();
        if before != 0 && changes.iter().any(|change| change.original.is_empty()) {
            let existing: std::collections::BTreeSet<_> = self
                .changes
                .iter()
                .filter(|old| old.original.is_empty())
                .map(|old| old.original.start)
                .collect();
            if changes
                .iter()
                .any(|new| new.original.is_empty() && existing.contains(&new.original.start))
            {
                return Err(invalid(
                    "combine insertions at the same location in one batch",
                ));
            }
        }
        self.changes.extend(changes);
        // Pre-existing low-level patches may overlap this batch.
        if before != 0
            && let Err(err) = self.plan()
        {
            self.changes.truncate(before);
            return Err(err);
        }
        Ok(count)
    }
}

struct Step {
    name: String,
    row: Option<usize>,
}

struct Request {
    path: Vec<Step>,
    key: String,
    value: value::Literal,
}

/// The closure receives a fresh builder. Errors are returned once, by
/// Document::batch_write or Editor::batch, before applying any changes.
#[derive(Default)]
pub struct Batch {
    requests: Vec<Request>,
    error: Option<io::Error>,
}

impl Batch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append commands in caller order. Conflict checks run once at staging.
    pub fn extend(&mut self, mut other: Self) {
        if self.error.is_none() {
            self.error = other.error;
        }
        self.requests.append(&mut other.requests);
    }

    /// Imperative shorthand. Every element names one literal path component.
    pub fn set<T: BatchValue>(&mut self, path: &[&str], input: T::Input<'_>) {
        let Some((&name, sections)) = path.split_last() else {
            self.error
                .get_or_insert_with(|| invalid("empty batch path"));
            return;
        };
        let section = Section {
            batch: self,
            path: sections
                .iter()
                .map(|name| Step {
                    name: (*name).to_owned(),
                    row: None,
                })
                .collect(),
        };
        section.key(name).value::<T>(input)
    }

    pub fn section(&mut self, name: impl Into<String>) -> Section<'_> {
        Section {
            batch: self,
            path: Vec::new(),
        }
        .section(name)
    }

    pub fn key(&mut self, name: impl Into<String>) -> Key<'_> {
        Section {
            batch: self,
            path: Vec::new(),
        }
        .key(name)
    }
}

#[must_use = "finish the path with .key(...).value::<T>(...)"]
pub struct Section<'a> {
    batch: &'a mut Batch,
    path: Vec<Step>,
}

impl<'a> Section<'a> {
    /// Each argument is one logical key, even if it contains dots.
    pub fn section(mut self, name: impl Into<String>) -> Self {
        self.path.push(Step {
            name: name.into(),
            row: None,
        });
        self
    }

    /// Select a zero-based array-of-tables element. It must already exist.
    pub fn at(mut self, index: usize) -> Self {
        let row = &mut self.path.last_mut().expect("section must have a name").row;
        if row.replace(index).is_some() {
            self.batch
                .error
                .get_or_insert_with(|| invalid("repeated row selector"));
        }
        self
    }

    pub fn key(self, name: impl Into<String>) -> Key<'a> {
        Key {
            section: self,
            name: name.into(),
        }
    }
}

#[must_use = "finish the assignment with .value::<T>(...)"]
pub struct Key<'a> {
    section: Section<'a>,
    name: String,
}

impl Key<'_> {
    /// Encode a literal. Dates accept one- or two-digit month and day.
    pub fn value<T: BatchValue>(self, input: T::Input<'_>) {
        let Section { batch, path } = self.section;
        if batch.error.is_some() {
            return;
        }
        match T::encode(input) {
            Ok(value) => batch.requests.push(Request {
                path,
                key: self.name,
                value,
            }),
            Err(err) => batch.error = Some(err),
        }
    }
}
