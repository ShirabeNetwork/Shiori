use crate::{Editor, invalid};
use std::fs::{File, Metadata};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

/// A stable input snapshot with independent positional reads. Concurrent
/// calls must see the same bytes and length throughout the edit session.
pub trait ReadAt: Sync {
    fn source_len(&self) -> u64;

    /// Fill the entire buffer, or return an error.
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;

    /// Optional borrowed view of the same snapshot for direct block scans.
    fn as_bytes(&self) -> Option<&[u8]> {
        None
    }

    /// Reject a stale snapshot before planning or publishing changes.
    fn unchanged(&self) -> io::Result<()> {
        Ok(())
    }
}

impl ReadAt for &[u8] {
    fn source_len(&self) -> u64 {
        self.len() as u64
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let bytes = usize::try_from(offset)
            .ok()
            .and_then(|at| self.get(at..))
            .and_then(|tail| tail.get(..buf.len()))
            .ok_or(ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(bytes);
        Ok(())
    }

    fn as_bytes(&self) -> Option<&[u8]> {
        Some(self)
    }
}

/// The original input as a sequential [`Read`], independent of staged edits.
/// Created by [`Editor::reader`].
///
/// Each call becomes one positional read of the requested size, so no
/// buffering is needed around it. The snapshot is checked before the first
/// byte and again before the end is reported.
pub struct Reader<'a, S = FileSource> {
    source: &'a S,
    offset: u64,
}

impl<S: ReadAt> Editor<S> {
    /// Feed the original input to a parser or any other consumer of
    /// [`Read`]. For borrowed access in FULL mode use [`Editor::as_bytes`].
    ///
    /// ```
    /// use shiori_edit::Editor;
    /// use std::io::Read;
    ///
    /// let mut editor = Editor::from_source(b"[a]\nx = 1\n".as_slice());
    /// editor.replace(8..9, "2")?;
    /// let mut text = String::new();
    /// editor.reader().read_to_string(&mut text)?;
    /// assert_eq!(text, "[a]\nx = 1\n");
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn reader(&self) -> Reader<'_, S> {
        Reader {
            source: &self.input,
            offset: 0,
        }
    }
}

impl<S: ReadAt> Read for Reader<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let rest = self.source.source_len() - self.offset;
        let n = rest.min(buf.len() as u64) as usize;
        if self.offset == 0 || rest == 0 {
            self.source.unchanged()?;
        }
        if n != 0 {
            self.source.read_exact_at(self.offset, &mut buf[..n])?;
            self.offset += n as u64;
        }
        Ok(n)
    }
}

/// How file-backed editors supply bytes to the same planner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoadMode {
    /// Bounded positional reads, including for files larger than memory.
    #[default]
    Stream,
    /// Read and retain one contiguous input buffer at open time.
    Full,
}

/// File snapshot used by [Editor::open]. The caller must prevent concurrent
/// modifications. Metadata checks catch common changes but provide no lock.
pub struct FileSource {
    pub(crate) file: File,
    path: PathBuf,
    resident: Option<Vec<u8>>,
    pub(crate) before: Metadata,
}

impl Editor {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::open_with_mode(path, LoadMode::Stream)
    }

    /// Keep a file handle in both modes for cloning and change detection.
    pub fn open_with_mode(path: impl AsRef<Path>, mode: LoadMode) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        let file = File::open(&path)?;
        let before = file.metadata()?;
        if !before.is_file() {
            return Err(invalid("expected a regular file"));
        }
        let resident = match mode {
            LoadMode::Stream => None,
            LoadMode::Full => {
                let len = usize::try_from(before.len())
                    .map_err(|_| invalid("input too large for FULL"))?;
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(len).map_err(io::Error::other)?;
                (&file).take(before.len()).read_to_end(&mut bytes)?;
                if bytes.len() != len {
                    return Err(ErrorKind::UnexpectedEof.into());
                }
                Some(bytes)
            }
        };
        let input = FileSource {
            file,
            path,
            before,
            resident,
        };
        if mode == LoadMode::Full {
            input.unchanged()?;
        }
        Ok(Self::from_source(input))
    }
}

impl ReadAt for FileSource {
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        match self.as_bytes() {
            Some(bytes) => bytes.read_exact_at(offset, buf),
            None => read_at(&self.file, offset, buf),
        }
    }

    fn as_bytes(&self) -> Option<&[u8]> {
        self.resident.as_deref()
    }

    fn source_len(&self) -> u64 {
        self.before.len()
    }

    fn unchanged(&self) -> io::Result<()> {
        if !same_snapshot(&self.before, &self.path.metadata()?) {
            return Err(io::Error::other("input changed after opening"));
        }
        Ok(())
    }
}

// Snapshot checks are conservative and do not replace the caller's
// responsibility to exclude concurrent writers.
pub(crate) fn same_snapshot(a: &Metadata, b: &Metadata) -> bool {
    #[cfg(unix)]
    let same_file = {
        use std::os::unix::fs::MetadataExt;
        (a.dev(), a.ino(), a.ctime(), a.ctime_nsec())
            == (b.dev(), b.ino(), b.ctime(), b.ctime_nsec())
    };
    #[cfg(windows)]
    let same_file = matches!((a.created(), b.created()), (Ok(x), Ok(y)) if x == y);
    same_file
        && a.len() == b.len()
        && matches!((a.modified(), b.modified()), (Ok(x), Ok(y)) if x == y)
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
