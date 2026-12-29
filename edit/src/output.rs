use crate::{Plan, Segment, invalid};
use rayon::prelude::*;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::ops::Range;
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub struct SaveOptions {
    /// Attempt a filesystem clone before writing changed output ranges.
    pub clone_unchanged: bool,
    /// Maximum size of each positional I/O request and worker buffer.
    pub block_bytes: usize,
    /// Sync file contents before renaming. Directory fsync is up to the caller.
    pub sync_file: bool,
}

impl Default for SaveOptions {
    fn default() -> Self {
        Self {
            clone_unchanged: true,
            block_bytes: 512 * 1024,
            sync_file: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SaveStats {
    pub output_bytes: u64,
    /// Logical bytes explicitly written, not physical storage traffic.
    pub written_bytes: u64,
    pub cloned: bool,
    pub tasks: u64,
}

#[cfg(unix)]
fn write_at(file: &File, offset: u64, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(bytes, offset)
}

#[cfg(windows)]
fn write_at(file: &File, mut offset: u64, mut bytes: &[u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !bytes.is_empty() {
        let n = file.seek_write(bytes, offset)?;
        if n == 0 {
            return Err(ErrorKind::WriteZero.into());
        }
        offset += n as u64;
        bytes = &bytes[n..];
    }
    Ok(())
}

struct Run {
    bytes: Range<u64>,
    first_job: u64,
}

impl Plan<'_> {
    /// Write to a private file beside the destination, then atomically rename
    /// it. The output path can be the source. Reopen after saving in place.
    pub fn save(&self, path: impl AsRef<Path>, options: SaveOptions) -> io::Result<SaveStats> {
        self.save_checked(path, options, |_| Ok(()))
    }

    /// Check the staged output before publication. A failing read-only check
    /// or write leaves the destination unchanged.
    pub fn save_checked(
        &self,
        path: impl AsRef<Path>,
        options: SaveOptions,
        verify: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<SaveStats> {
        if options.block_bytes == 0 || options.block_bytes > 64 * 1024 * 1024 {
            return Err(invalid("block size must be in 1..=64 MiB"));
        }
        let dest = std::path::absolute(path)?;
        let parent = dest
            .parent()
            .ok_or_else(|| invalid("missing output directory"))?;
        let permissions = match dest.symlink_metadata() {
            Ok(m) if m.is_file() => m.permissions(),
            Ok(_) => return Err(invalid("refusing a non-regular destination")),
            Err(e) if e.kind() == ErrorKind::NotFound => self.source.before.permissions(),
            Err(e) => return Err(e),
        };
        self.source.unchanged()?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".shiori-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir_in(parent)?;
        let temp = dir.path().join("output");
        let reusable = options.clone_unchanged
            && self
                .pieces
                .iter()
                .any(|p| matches!(&p.segment,Segment::Copy(r) if r.start==p.output.start));
        let cloned =
            reusable && reflink_copy::reflink_file_to_path(&self.source.file, &temp).is_ok();
        let file = if cloned {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
            }
            OpenOptions::new().write(true).open(&temp)?
        } else {
            File::create_new(&temp)?
        };
        file.set_len(self.len)?;
        let stats = self.render(&file, cloned, options.block_bytes as u64)?;
        verify(&temp)?;
        #[cfg(unix)]
        let permissions = {
            use std::os::unix::fs::PermissionsExt;
            fs::Permissions::from_mode(permissions.mode() & 0o777)
        };
        file.set_permissions(permissions)?;
        if options.sync_file {
            file.sync_all()?;
        }
        drop(file);
        self.source.unchanged()?;
        fs::rename(&temp, dest)?;
        Ok(stats)
    }

    // Only aligned copies are inherited from a clone. A variable-length
    // edit can shift a suffix until another edit cancels the displacement.
    fn render(&self, file: &File, cloned: bool, block: u64) -> io::Result<SaveStats> {
        let mut ranges: Vec<Range<u64>> = Vec::new();
        for p in &self.pieces {
            if cloned && matches!(&p.segment, Segment::Copy(r) if r.start==p.output.start) {
                continue;
            }
            if let Some(last) = ranges.last_mut().filter(|r| r.end == p.output.start) {
                last.end = p.output.end;
            } else {
                ranges.push(p.output.clone());
            }
        }
        let mut tasks = 0;
        let mut written_bytes = 0;
        let runs: Vec<_> = ranges
            .into_iter()
            .map(|bytes| {
                let first_job = tasks;
                let n = bytes.end - bytes.start;
                written_bytes += n;
                tasks += n.div_ceil(block);
                Run { bytes, first_job }
            })
            .collect();

        // The schedule is O(number of edits), even for a sparse TiB input.
        // Each job owns a disjoint destination range, with no writer queue.
        let job = |scratch: &mut Vec<u8>, id: u64| -> io::Result<()> {
            let run = &runs[runs.partition_point(|r| r.first_job <= id) - 1];
            let at = run.bytes.start + (id - run.first_job) * block;
            let n = block.min(run.bytes.end - at) as usize;
            if scratch.len() < n {
                scratch.resize(n, 0);
            }
            self.read_at(at, &mut scratch[..n])?;
            write_at(file, at, &scratch[..n])
        };
        if tasks == 1 {
            job(&mut Vec::new(), 0)?;
        } else if tasks > 1 {
            // Fixed number of scratch buffers, independent of file size.
            let workers = (rayon::current_num_threads() as u64).min(tasks) as usize;
            let next = std::sync::atomic::AtomicU64::new(0);
            (0..workers)
                .into_par_iter()
                .try_for_each(|_| -> io::Result<()> {
                    let mut scratch = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= tasks {
                            break;
                        }
                        job(&mut scratch, i)?;
                    }
                    Ok(())
                })?;
        }
        Ok(SaveStats {
            output_bytes: self.len,
            written_bytes,
            cloned,
            tasks,
        })
    }
}
