use crate::{Editor, invalid};
use std::fs::{File, Metadata};
use std::io::{self, ErrorKind};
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

/// File snapshot used by [Editor::open]. The caller must prevent concurrent
/// modifications. Metadata checks catch common changes but provide no lock.
pub struct FileSource {
    pub(crate) file: File,
    path: PathBuf,
    pub(crate) before: Metadata,
}

impl Editor {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        let file = File::open(&path)?;
        let before = file.metadata()?;
        if !before.is_file() {
            return Err(invalid("expected a regular file"));
        }
        Ok(Self::from_source(FileSource { file, path, before }))
    }
}

impl ReadAt for FileSource {
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        read_at(&self.file, offset, buf)
    }

    fn source_len(&self) -> u64 {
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
