#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
mod batch;
mod index;
mod output;
mod scan;

pub use batch::{Batch, BatchValue, Date, Datetime, Document, Key, Section};
pub use index::{Location, ValueIndex};
pub use output::{SaveOptions, SaveStats};
pub use scan::{Assignment, quote};
use std::fs::{File, Metadata};
use std::io::{self, ErrorKind, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

fn invalid(msg: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidInput, msg.to_owned())
}

fn check(range: &Range<u64>, len: u64) -> io::Result<()> {
    if range.start > range.end || range.end > len {
        return Err(invalid("invalid byte range"));
    }
    Ok(())
}

#[cfg(unix)]
fn read_at(f: &File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.read_exact_at(buf, offset)
}

#[cfg(windows)]
fn read_at(f: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_read(buf, offset)?;
        if n == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

enum Replacement {
    Text(String),
    Copy(Range<u64>),
}

struct Change {
    original: Range<u64>,
    replacement: Replacement,
}

/// Byte ranges refer to the unedited file, never to earlier edits.
/// Caller must exclude concurrent source modifications.
pub struct Editor {
    file: File,
    path: PathBuf,
    before: Metadata,
    changes: Vec<Change>,
}

impl Editor {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        let file = File::open(&path)?;
        let before = file.metadata()?;
        if !before.is_file() {
            return Err(invalid("expected a regular file"));
        }
        Ok(Self {
            file,
            path,
            before,
            changes: Vec::new(),
        })
    }

    pub fn source_len(&self) -> u64 {
        self.before.len()
    }

    fn unchanged(&self) -> io::Result<()> {
        let now = self.path.metadata()?;
        #[cfg(unix)]
        let same_file = {
            use std::os::unix::fs::MetadataExt;
            (now.dev(), now.ino()) == (self.before.dev(), self.before.ino())
        };
        #[cfg(windows)]
        let same_file = now.created()? == self.before.created()?;
        if !same_file
            || now.len() != self.before.len()
            || now.modified()? != self.before.modified()?
        {
            return Err(io::Error::other("input changed after opening"));
        }
        Ok(())
    }

    /// Read an original file slice into caller-owned storage.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if offset > self.source_len() || buf.len() as u64 > self.source_len() - offset {
            return Err(invalid("read exceeds input"));
        }
        read_at(&self.file, offset, buf)
    }

    /// Raw text edit. The caller chooses UTF-8 and TOML token boundaries.
    pub fn replace(&mut self, range: Range<u64>, text: impl Into<String>) -> io::Result<()> {
        check(&range, self.source_len())?;
        self.changes.push(Change {
            original: range,
            replacement: Replacement::Text(text.into()),
        });
        Ok(())
    }

    pub fn insert(&mut self, at: u64, text: impl Into<String>) -> io::Result<()> {
        self.replace(at..at, text)
    }

    pub fn delete(&mut self, range: Range<u64>) -> io::Result<()> {
        self.replace(range, "")
    }

    /// Insert or replace with a lazy slice of the original file. The two
    /// ranges may overlap, since writes never mutate the original handle.
    pub fn splice(&mut self, range: Range<u64>, source: Range<u64>) -> io::Result<()> {
        check(&range, self.source_len())?;
        check(&source, self.source_len())?;
        self.changes.push(Change {
            original: range,
            replacement: Replacement::Copy(source),
        });
        Ok(())
    }

    pub fn clear(&mut self) {
        self.changes.clear();
    }

    /// Sort once. Insertions at a boundary precede a replacement starting
    /// there. Multiple insertions at the same offset keep submission order.
    pub fn plan(&self) -> io::Result<Plan<'_>> {
        self.unchanged()?;
        let mut changes: Vec<_> = self.changes.iter().collect();
        changes.sort_by_key(|ch| (ch.original.start, ch.original.end));
        let mut plan = Plan {
            source: self,
            pieces: Vec::new(),
            len: 0,
        };
        let mut pos = 0;
        for change in changes {
            let r = &change.original;
            if r.start < pos {
                return Err(invalid("overlapping edits"));
            }
            plan.push(Segment::Copy(pos..r.start))?;
            plan.push(match &change.replacement {
                Replacement::Text(text) => Segment::Text(text.as_bytes()),
                Replacement::Copy(slice) => Segment::Copy(slice.clone()),
            })?;
            pos = r.end;
        }
        plan.push(Segment::Copy(pos..self.source_len()))?;
        Ok(plan)
    }
}

/// Ordered delta instructions. A Copy references the original file, and
/// a Text borrows replacement bytes. No unmodified bytes are materialized.
#[derive(Clone, Debug)]
pub enum Segment<'a> {
    Copy(Range<u64>),
    Text(&'a [u8]),
}

struct Piece<'a> {
    output: Range<u64>,
    segment: Segment<'a>,
}

pub struct Plan<'a> {
    source: &'a Editor,
    pieces: Vec<Piece<'a>>,
    len: u64,
}

impl<'a> Plan<'a> {
    fn push(&mut self, segment: Segment<'a>) -> io::Result<()> {
        let length = match &segment {
            Segment::Copy(r) => r.end - r.start,
            Segment::Text(s) => s.len() as u64,
        };
        if length == 0 {
            return Ok(());
        }
        let end = self
            .len
            .checked_add(length)
            .ok_or_else(|| invalid("output size overflow"))?;
        self.pieces.push(Piece {
            output: self.len..end,
            segment,
        });
        self.len = end;
        Ok(())
    }

    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn segments(&self) -> impl Iterator<Item = (Range<u64>, &Segment<'a>)> {
        self.pieces.iter().map(|p| (p.output.clone(), &p.segment))
    }

    /// Build a lazy subplan in edited byte coordinates. Its first byte
    /// becomes offset zero. Only intersecting pieces are visited, and the
    /// result supports the same parallel save operation as a complete plan.
    pub fn slice(&self, range: Range<u64>) -> io::Result<Plan<'a>> {
        check(&range, self.len)?;
        let mut sub = Plan {
            source: self.source,
            pieces: Vec::new(),
            len: 0,
        };
        let first = self.pieces.partition_point(|p| p.output.end <= range.start);
        for p in &self.pieces[first..] {
            if p.output.start >= range.end {
                break;
            }
            let start = range.start.saturating_sub(p.output.start);
            let end = range.end.min(p.output.end) - p.output.start;
            sub.push(match &p.segment {
                Segment::Copy(src) => Segment::Copy(src.start + start..src.start + end),
                Segment::Text(s) => Segment::Text(&s[start as usize..end as usize]),
            })?;
        }
        Ok(sub)
    }

    /// Random-access preview in edited coordinates. Does not read the prefix.
    pub fn read_at(&self, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
        if offset > self.len || buf.len() as u64 > self.len - offset {
            return Err(invalid("read exceeds output"));
        }
        let mut i = self.pieces.partition_point(|p| p.output.end <= offset);
        while !buf.is_empty() {
            let p = &self.pieces[i];
            let skip = offset - p.output.start;
            let n = (p.output.end - offset).min(buf.len() as u64) as usize;
            let (dst, rest) = buf.split_at_mut(n);
            match &p.segment {
                Segment::Copy(src) => self.source.read_at(src.start + skip, dst)?,
                Segment::Text(s) => dst.copy_from_slice(&s[skip as usize..skip as usize + n]),
            }
            offset += n as u64;
            i += 1;
            buf = rest;
        }
        Ok(())
    }

    pub fn write_to(&self, out: impl Write) -> io::Result<()> {
        self.write_slice(0..self.len, out)
    }

    /// The output stream must be independent of the source file.
    pub fn write_slice(&self, range: Range<u64>, mut out: impl Write) -> io::Result<()> {
        check(&range, self.len)?;
        self.source.unchanged()?;
        let mut buf = vec![0u8; (range.end - range.start).min(256 * 1024) as usize];
        let mut pos = range.start;
        while pos < range.end {
            let n = (range.end - pos).min(buf.len() as u64) as usize;
            self.read_at(pos, &mut buf[..n])?;
            out.write_all(&buf[..n])?;
            pos += n as u64;
        }
        Ok(())
    }
}
