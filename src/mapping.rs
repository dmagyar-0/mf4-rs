//! The only place that memory-maps files, and the only `unsafe` code of the
//! crate's core.
//!
//! A mapped file is handed out as `&[u8]`, which promises that the bytes never
//! change. No operating system enforces that: while a file is mapped, nobody
//! may write to it or shorten it. A write by another program changes values
//! under a live reference; a truncation makes the next access to the lost
//! pages kill the process (`SIGBUS` on Unix). A length check cannot prevent
//! either, as the file can change at any time after it.
//!
//! The crate keeps its side of the promise: every operation that writes a file
//! it may also be reading goes through [`output_file`](crate::output_file),
//! which replaces the file instead of changing it, so existing mappings keep
//! the old contents. Other writers are the caller's responsibility, which the
//! documentation of every public function that maps a file says. Callers who
//! cannot guarantee it use `Mdf::from_bytes` or `FileRangeReader`.
#![allow(unsafe_code)]

use std::fs::File;
use std::io::Result;
use std::path::Path;
use std::sync::Arc;

use memmap2::{Mmap, MmapMut};

/// Map `file` for reading.
pub(crate) fn map(file: &File) -> Result<Mmap> {
    // SAFETY: the mapping is private to the crate and only read through
    // `&[u8]`. That nobody else changes or shortens the file meanwhile is the
    // documented obligation of the public callers (see the module docs).
    unsafe { Mmap::map(file) }
}

/// Map `file` for writing.
pub(crate) fn map_mut(file: &File) -> Result<MmapMut> {
    // SAFETY: as in `map`. The only user (`MmapWriter`) owns both the file
    // handle and the mapping, and sets the length before mapping.
    unsafe { MmapMut::map_mut(file) }
}

/// The mapping of the file opened last, for a source that is read many times.
///
/// Every use asks the system whether the path still names the same, unchanged
/// file, and maps it again when it does not. Only Unix keeps the mapping: on
/// Windows a mapped file cannot be replaced or deleted.
#[derive(Default)]
pub(crate) struct KeptMapping {
    #[cfg(unix)]
    kept: std::sync::Mutex<Option<(FileState, Arc<Mmap>)>>,
}

/// Device, inode, size, and the times of the last change of a file's content
/// and of its inode (seconds, nanoseconds). A mapped file keeps its inode, so
/// another file cannot have the same one.
#[cfg(unix)]
type FileState = (u64, u64, u64, [i64; 4]);

impl KeptMapping {
    /// The file at `path`, mapped for reading.
    #[cfg(unix)]
    pub(crate) fn open(&self, path: &Path) -> Result<Arc<Mmap>> {
        use std::os::unix::fs::MetadataExt;
        let state = |m: std::fs::Metadata| {
            let times = [m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()];
            (m.dev(), m.ino(), m.size(), times)
        };
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((mapped, mmap)) = &*kept
            && std::fs::metadata(path).is_ok_and(|m| state(m) == *mapped)
        {
            return Ok(mmap.clone());
        }
        *kept = None;
        let file = File::open(path)?;
        let opened = state(file.metadata()?);
        let mmap = Arc::new(map(&file)?);
        *kept = Some((opened, mmap.clone()));
        Ok(mmap)
    }

    /// The file at `path`, mapped for reading.
    #[cfg(not(unix))]
    pub(crate) fn open(&self, path: &Path) -> Result<Arc<Mmap>> {
        map(&File::open(path)?).map(Arc::new)
    }
}

impl Clone for KeptMapping {
    /// A clone maps the file itself.
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for KeptMapping {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeptMapping")
    }
}
