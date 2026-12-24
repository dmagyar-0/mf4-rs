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
