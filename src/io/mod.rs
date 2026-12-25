//! Readers that serve byte ranges of a file: from memory, a file on disk or a
//! URL. The parsing code reads through [`ByteRangeReader`], so it works with
//! any of them.

#[cfg(feature = "http")]
mod http;

#[cfg(feature = "http")]
pub use http::HttpRangeReader;

use std::borrow::Cow;

use crate::error::MdfError;

/// Trait for reading byte ranges from different sources (files, HTTP, etc.)
pub trait ByteRangeReader {
    /// What a failed read returns.
    type Error;

    /// Read bytes from the specified range
    /// Returns the requested bytes or an error
    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, Self::Error>;

    /// [`read_range`](Self::read_range) for bytes that are only looked at: a
    /// reader that holds the file in memory lends them instead of copying.
    fn read_range_cow(&mut self, offset: u64, length: u64) -> Result<Cow<'_, [u8]>, Self::Error> {
        self.read_range(offset, length).map(Cow::Owned)
    }

    /// Read an *optional* metadata range that the walk can proceed without.
    ///
    /// Behaves exactly like [`read_range`](Self::read_range) by default, so
    /// on-demand readers (file, HTTP) are unaffected. Incremental readers that
    /// *gather* the ranges they still need — rather than fetching one at a time
    /// — override this to record a gap and return `Ok(None)` instead of
    /// aborting. That lets a single metadata walk collect **every** still-missing
    /// leaf range (channel names, units, group comments) at once, turning an
    /// O(N²) fetch-restart loop into a handful of passes. Returning `None` means
    /// "these bytes are not available yet"; the caller treats the value as
    /// absent for this pass. Structural reads (block headers whose bytes yield
    /// the next link address) must keep using [`read_range`](Self::read_range) —
    /// the walk cannot continue past those without the real bytes.
    fn read_range_optional(&mut self, offset: u64, length: u64) -> Result<Option<Vec<u8>>, Self::Error> {
        self.read_range(offset, length).map(Some)
    }

    /// Told the size of the file, by a caller who knows it, before the first
    /// read. [`CachingRangeReader`] then never asks for bytes past the end,
    /// which many sources refuse.
    fn size_hint(&mut self, _size: u64) {}

    /// True when this reader is a gap-discovery probe: it cannot serve every
    /// range and records the misses instead of returning data. Metadata walks
    /// may then skip an unreadable subtree and keep discovering gaps elsewhere
    /// rather than aborting on the first miss.
    ///
    /// A walk driven by a probing reader produces a **partial** result: callers
    /// MUST discard it and retry once the recorded ranges have been supplied.
    fn is_probing(&self) -> bool {
        false
    }
}

/// Whether `error` only means that a gap-gathering `reader` does not have the
/// bytes yet, so that the walk may skip them in this pass.
pub(crate) fn is_gap<R: ByteRangeReader<Error = MdfError>>(reader: &R, error: &MdfError) -> bool {
    // Past the end of the file (`BoundedReader`): no pass will have them.
    reader.is_probing() && !matches!(error, MdfError::TooShortBuffer { .. })
}

/// `length` bytes of `data` at `offset`. A forged range is an error.
fn slice_range(data: &[u8], offset: u64, length: u64) -> Result<&[u8], MdfError> {
    offset
        .checked_add(length)
        .and_then(|end| data.get(usize::try_from(offset).ok()?..usize::try_from(end).ok()?))
        .ok_or_else(|| MdfError::too_short(data.len(), offset.saturating_add(length)))
}

/// Local file reader implementation.
///
/// Not available on `wasm32-unknown-unknown`; implement [`ByteRangeReader`] over
/// a `Cursor<Vec<u8>>` or a JS `Blob`-backed reader instead.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct FileRangeReader {
    file: std::fs::File,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileRangeReader {
    /// Open the file at `file_path`.
    pub fn new(file_path: &str) -> Result<Self, MdfError> {
        let file = std::fs::File::open(file_path).map_err(|e| MdfError::at_path(e, "open", file_path))?;
        Ok(Self { file })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ByteRangeReader for FileRangeReader {
    type Error = MdfError;

    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, Self::Error> {
        use std::io::{Read, Seek, SeekFrom};

        // Validate against the real file length *before* allocating: a forged
        // or stale index could otherwise request an absurd length and abort
        // the process on allocation failure.
        let file_len = self.file.metadata().map_err(MdfError::IOError)?.len();
        match offset.checked_add(length) {
            Some(end) if end <= file_len => {}
            _ => {
                return Err(MdfError::TooShortBuffer {
                    actual: file_len as usize,
                    expected: offset.saturating_add(length) as usize,
                    file: file!(),
                    line: line!(),
                });
            }
        }

        self.file.seek(SeekFrom::Start(offset)).map_err(MdfError::IOError)?;

        let mut buffer = vec![0u8; length as usize];
        self.file.read_exact(&mut buffer).map_err(MdfError::IOError)?;

        Ok(buffer)
    }
}

/// Memory-mapped file reader implementation.
///
/// Not available on `wasm32-unknown-unknown`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct MmapRangeReader {
    pub(crate) mmap: std::sync::Arc<memmap2::Mmap>,
}

#[cfg(not(target_arch = "wasm32"))]
impl MmapRangeReader {
    /// Map the file at `file_path`.
    ///
    /// The file must not be modified or truncated while it is in use: an outside
    /// write can change values already handed out, and a truncation can terminate
    /// the process (`SIGBUS`). Replacing the file (writing a new one and renaming
    /// it) is safe. [`FileRangeReader`] maps nothing.
    pub fn new(file_path: &str) -> Result<Self, MdfError> {
        let file = std::fs::File::open(file_path).map_err(|e| MdfError::at_path(e, "open", file_path))?;
        let mmap = crate::mapping::map(&file).map_err(MdfError::IOError)?;
        Ok(Self { mmap: mmap.into() })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ByteRangeReader for MmapRangeReader {
    type Error = MdfError;

    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, Self::Error> {
        slice_range(&self.mmap, offset, length).map(<[u8]>::to_vec)
    }

    fn read_range_cow(&mut self, offset: u64, length: u64) -> Result<Cow<'_, [u8]>, Self::Error> {
        slice_range(&self.mmap, offset, length).map(Cow::Borrowed)
    }
}

/// In-memory byte-slice reader — available on all targets including WASM.
///
/// Wraps an owned `Vec<u8>` and satisfies [`ByteRangeReader`] by slicing
/// directly into it.  Useful when the entire file has already been loaded
/// into memory (e.g. via `Blob.arrayBuffer()` in a browser Worker).
pub struct SliceRangeReader {
    data: Vec<u8>,
}

impl std::fmt::Debug for SliceRangeReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SliceRangeReader({} bytes)", self.data.len())
    }
}

impl SliceRangeReader {
    /// Read from `data`, the bytes of a whole file.
    pub fn new(data: Vec<u8>) -> Self {
        Self { data }
    }
}

impl ByteRangeReader for SliceRangeReader {
    type Error = MdfError;

    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, Self::Error> {
        slice_range(&self.data, offset, length).map(<[u8]>::to_vec)
    }

    fn read_range_cow(&mut self, offset: u64, length: u64) -> Result<Cow<'_, [u8]>, Self::Error> {
        slice_range(&self.data, offset, length).map(Cow::Borrowed)
    }
}

/// Borrowing counterpart to [`SliceRangeReader`] — a [`ByteRangeReader`] over a
/// borrowed `&[u8]` (e.g. a memory map), so the mmap-based index paths can
/// reuse the generic reader logic without cloning the whole file into a `Vec`.
pub(crate) struct BorrowedSliceReader<'a> {
    pub(crate) data: &'a [u8],
}

impl<'a> ByteRangeReader for BorrowedSliceReader<'a> {
    type Error = MdfError;

    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, Self::Error> {
        slice_range(self.data, offset, length).map(<[u8]>::to_vec)
    }

    fn read_range_cow(&mut self, offset: u64, length: u64) -> Result<Cow<'_, [u8]>, Self::Error> {
        slice_range(self.data, offset, length).map(Cow::Borrowed)
    }
}

/// Caching wrapper around any [`ByteRangeReader`].
///
/// During the metadata phase of building an [`MdfIndex`](crate::MdfIndex), the parser issues
/// many small reads (block headers, channel metadata, text blocks). Without
/// caching, each becomes a round-trip on a remote backend. `CachingRangeReader`
/// fetches in larger aligned chunks (default 1 MiB) and serves overlapping
/// reads from memory, collapsing hundreds of small reads into a handful of
/// underlying requests.
///
/// For value reads — which span large slices of data blocks — call
/// [`CachingRangeReader::set_bypass`] to forward each read directly to the
/// underlying reader without populating the cache.
pub struct CachingRangeReader<R: ByteRangeReader<Error = MdfError>> {
    inner: R,
    chunks: std::collections::BTreeMap<u64, Vec<u8>>,
    chunk_size: u64,
    bypass: bool,
    underlying_requests: u64,
    cache_hits: u64,
    /// Total size of the underlying resource, once learned. Whole-chunk
    /// fetches are clamped against it so strict inner readers (which error on
    /// reads past EOF) still work when the resource size is not a multiple of
    /// `chunk_size`.
    known_size: Option<u64>,
}

/// A read of more chunks than this goes straight to the wrapped reader.
const MAX_CACHED_CHUNKS: u64 = 1024;

/// Refuses reads past the end of the file, as a reader of local data does. A
/// remote reader would ask for them, and a gap-gathering one report them.
pub(crate) struct BoundedReader<'a, R> {
    pub(crate) inner: &'a mut R,
    pub(crate) size: u64,
}

impl<R: ByteRangeReader<Error = MdfError>> BoundedReader<'_, R> {
    fn check(&self, offset: u64, length: u64) -> Result<(), MdfError> {
        match offset.checked_add(length) {
            Some(end) if end <= self.size => Ok(()),
            _ => Err(MdfError::too_short(self.size as usize, offset.saturating_add(length))),
        }
    }
}

impl<R: ByteRangeReader<Error = MdfError>> ByteRangeReader for BoundedReader<'_, R> {
    type Error = MdfError;

    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
        self.check(offset, length)?;
        self.inner.read_range(offset, length)
    }

    fn read_range_cow(&mut self, offset: u64, length: u64) -> Result<Cow<'_, [u8]>, MdfError> {
        self.check(offset, length)?;
        self.inner.read_range_cow(offset, length)
    }

    fn read_range_optional(&mut self, offset: u64, length: u64) -> Result<Option<Vec<u8>>, MdfError> {
        self.check(offset, length)?;
        self.inner.read_range_optional(offset, length)
    }

    fn is_probing(&self) -> bool {
        self.inner.is_probing()
    }
}

impl<R: ByteRangeReader<Error = MdfError>> std::fmt::Debug for CachingRangeReader<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachingRangeReader")
            .field("chunk_size", &self.chunk_size)
            .field("chunks", &self.chunks.len())
            .field("underlying_requests", &self.underlying_requests)
            .finish_non_exhaustive()
    }
}

impl<R: ByteRangeReader<Error = MdfError>> CachingRangeReader<R> {
    /// The wrapped reader and every cached chunk as `(offset, bytes)`.
    #[cfg(feature = "http")]
    pub(crate) fn into_parts(self) -> (R, Vec<(u64, Vec<u8>)>) {
        let chunk_size = self.chunk_size;
        let chunks = self
            .chunks
            .into_iter()
            .filter(|(_, bytes)| !bytes.is_empty())
            .map(|(i, bytes)| (i * chunk_size, bytes))
            .collect();
        (self.inner, chunks)
    }

    /// Wrap a reader with the default chunk size (1 MiB).
    pub fn new(inner: R) -> Self {
        Self::with_chunk_size(inner, 1 << 20)
    }

    /// Wrap a reader with a custom chunk size in bytes.
    pub fn with_chunk_size(inner: R, chunk_size: u64) -> Self {
        assert!(chunk_size > 0, "chunk_size must be > 0");
        Self {
            inner,
            chunks: std::collections::BTreeMap::new(),
            chunk_size,
            bypass: false,
            underlying_requests: 0,
            cache_hits: 0,
            known_size: None,
        }
    }

    /// Tell the cache the total size of the underlying resource (e.g. from an
    /// HTTP size probe), so the final chunk is requested at its true length
    /// instead of failing short and being re-requested.
    pub fn set_known_size(&mut self, size: u64) {
        self.known_size = Some(size);
    }

    /// When set, reads are served from already-cached chunks when fully
    /// covered, and otherwise forward directly to the underlying reader without
    /// populating the cache. Use during value-read phases so large data-block
    /// fetches do not pollute the cache, while small metadata reads that were
    /// already pulled in during the index walk (such as a conversion block
    /// resolved lazily on first read) remain free.
    pub fn set_bypass(&mut self, bypass: bool) {
        self.bypass = bypass;
    }

    /// Number of read calls forwarded to the underlying reader.
    pub fn underlying_requests(&self) -> u64 {
        self.underlying_requests
    }

    /// Number of read calls fully satisfied from cache.
    pub fn cache_hits(&self) -> u64 {
        self.cache_hits
    }

    /// Try to satisfy a read entirely from chunks already in the cache,
    /// without issuing any underlying request. Returns `None` if any covering
    /// chunk is absent or too short (e.g. an EOF-clamped tail), leaving the
    /// caller to fetch. Used in bypass mode so small reads that land in
    /// already-fetched metadata chunks (e.g. a lazily-resolved conversion
    /// block) stay free, while large uncached data reads still forward straight
    /// through.
    fn try_serve_from_cache(&self, offset: u64, length: u64) -> Option<Vec<u8>> {
        let read_end = offset.checked_add(length)?;
        let first = offset / self.chunk_size;
        let last = (read_end - 1) / self.chunk_size;
        for i in first..=last {
            let chunk = self.chunks.get(&i)?;
            let chunk_start = i * self.chunk_size;
            let cached_end = chunk_start + chunk.len() as u64;
            let needed_end = read_end.min(chunk_start + self.chunk_size);
            if cached_end < needed_end {
                return None;
            }
        }
        let mut out = Vec::with_capacity(length.min(1 << 24) as usize);
        let mut remaining = length as usize;
        let mut cursor = offset;
        while remaining > 0 {
            let chunk_index = cursor / self.chunk_size;
            let chunk_offset = (cursor % self.chunk_size) as usize;
            let chunk = self.chunks.get(&chunk_index)?;
            if chunk_offset >= chunk.len() {
                return None;
            }
            let take = std::cmp::min(remaining, chunk.len() - chunk_offset);
            out.extend_from_slice(&chunk[chunk_offset..chunk_offset + take]);
            cursor += take as u64;
            remaining -= take;
            if take == 0 {
                return None;
            }
        }
        Some(out)
    }

    fn ensure_chunks(&mut self, first: u64, last: u64, requested_end: u64) -> Result<(), MdfError> {
        // Walk [first..=last], find each contiguous run of missing chunks,
        // issue one read per run.
        let mut idx = first;
        while idx <= last {
            if self.chunks.contains_key(&idx) {
                idx += 1;
                continue;
            }
            let run_start = idx;
            while idx <= last && !self.chunks.contains_key(&idx) {
                idx += 1;
            }
            let run_end = idx - 1;
            let read_offset = run_start * self.chunk_size;
            let mut read_len = (run_end - run_start + 1) * self.chunk_size;

            // Clamp against the known end of the resource: strict inner
            // readers reject reads past EOF, and the final chunk is allowed
            // to be short.
            if let Some(size) = self.known_size {
                if read_offset >= size {
                    for slot in run_start..=run_end {
                        self.chunks.insert(slot, Vec::new());
                    }
                    continue;
                }
                read_len = read_len.min(size - read_offset);
            }

            let bytes = match self.inner.read_range(read_offset, read_len) {
                Ok(b) => {
                    self.underlying_requests += 1;
                    b
                }
                Err(e) => {
                    self.underlying_requests += 1;
                    // Fewer bytes do not help against a refused or dropped request.
                    if matches!(&e, MdfError::Http { status, .. } if *status != Some(416)) {
                        return Err(e);
                    }
                    // The whole-chunk read may extend past EOF (the resource
                    // size need not be a multiple of chunk_size). Learn the
                    // true end from the error when it reports one, otherwise
                    // fall back to the span the caller actually asked for,
                    // and retry clamped.
                    let clamp_to = match &e {
                        MdfError::TooShortBuffer { actual, .. }
                            if (*actual as u64) > read_offset && (*actual as u64) < read_offset + read_len =>
                        {
                            self.known_size = Some(*actual as u64);
                            *actual as u64
                        }
                        _ if requested_end > read_offset && requested_end < read_offset + read_len => requested_end,
                        _ => return Err(e),
                    };
                    let b = self.inner.read_range(read_offset, clamp_to - read_offset)?;
                    self.underlying_requests += 1;
                    b
                }
            };

            // Split the response into chunk-sized pieces. The last chunk
            // may be short if the file ends partway through it.
            for (i, slot) in (run_start..=run_end).enumerate() {
                let start = i * self.chunk_size as usize;
                if start >= bytes.len() {
                    self.chunks.insert(slot, Vec::new());
                    continue;
                }
                let end = std::cmp::min(start + self.chunk_size as usize, bytes.len());
                self.chunks.insert(slot, bytes[start..end].to_vec());
            }
        }
        Ok(())
    }
}

impl<R: ByteRangeReader<Error = MdfError>> ByteRangeReader for CachingRangeReader<R> {
    type Error = MdfError;

    fn size_hint(&mut self, size: u64) {
        self.known_size.get_or_insert(size);
    }

    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
        if length == 0 {
            return Ok(Vec::new());
        }
        if self.bypass {
            // Serve from already-cached chunks when possible (e.g. a small
            // conversion block lazily resolved at read time that lands in a
            // metadata chunk fetched during the index walk); otherwise forward
            // the (typically large data-block) read straight through.
            if let Some(bytes) = self.try_serve_from_cache(offset, length) {
                self.cache_hits += 1;
                return Ok(bytes);
            }
            let bytes = self.inner.read_range(offset, length)?;
            self.underlying_requests += 1;
            return Ok(bytes);
        }

        // A length read from the file can be anything: refuse what cannot be
        // served before going through its chunks.
        let read_end = offset.saturating_add(length);
        if let Some(size) = self.known_size
            && read_end > size
        {
            return Err(MdfError::too_short(size as usize, read_end));
        }
        let first = offset / self.chunk_size;
        let last = (read_end - 1) / self.chunk_size;
        if last - first > MAX_CACHED_CHUNKS {
            self.underlying_requests += 1;
            return self.inner.read_range(offset, length);
        }

        // A chunk cached from an earlier EOF-clamped read may be shorter than
        // the span this read needs from it. Drop such chunks so ensure_chunks
        // refetches them (clamped to this read's span or the known size).
        for i in first..=last {
            if let Some(chunk) = self.chunks.get(&i) {
                let chunk_start = i * self.chunk_size;
                let cached_end = chunk_start + chunk.len() as u64;
                let mut needed_end = read_end.min(chunk_start + self.chunk_size);
                if let Some(size) = self.known_size {
                    needed_end = needed_end.min(size);
                }
                if cached_end < needed_end {
                    self.chunks.remove(&i);
                }
            }
        }

        // Track cache-hit metric only when no underlying read is required.
        let need_fetch = (first..=last).any(|i| !self.chunks.contains_key(&i));
        self.ensure_chunks(first, last, read_end)?;
        if !need_fetch {
            self.cache_hits += 1;
        }

        // Capacity capped so a forged huge length cannot abort on allocation.
        let mut out = Vec::with_capacity(length.min(1 << 24) as usize);
        let mut remaining = length as usize;
        let mut cursor = offset;
        while remaining > 0 {
            let chunk_index = cursor / self.chunk_size;
            let chunk_offset = (cursor % self.chunk_size) as usize;
            let chunk = self.chunks.get(&chunk_index).expect("chunk fetched above");
            if chunk_offset >= chunk.len() {
                return Err(MdfError::TooShortBuffer {
                    actual: chunk.len(),
                    expected: chunk_offset + 1,
                    file: file!(),
                    line: line!(),
                });
            }
            let take = std::cmp::min(remaining, chunk.len() - chunk_offset);
            out.extend_from_slice(&chunk[chunk_offset..chunk_offset + take]);
            cursor += take as u64;
            remaining -= take;
            if take == 0 {
                break;
            }
        }

        if out.len() != length as usize {
            return Err(MdfError::TooShortBuffer {
                actual: out.len(),
                expected: length as usize,
                file: file!(),
                line: line!(),
            });
        }

        Ok(out)
    }
}

/// Refuse a source whose size differs from the one the index was built from.
#[cfg(any(feature = "http", not(target_arch = "wasm32")))]
pub(crate) fn check_resource_size(source: &str, expected: u64, actual: u64) -> Result<(), MdfError> {
    if expected != 0 && actual != expected {
        return Err(MdfError::InvalidArgument(format!(
            "the source does not match the index: the index was built from a {expected}-byte \
             file but '{source}' is {actual} bytes — attach the file the index was built \
             from, or rebuild the index"
        )));
    }
    Ok(())
}
