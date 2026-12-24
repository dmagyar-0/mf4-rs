//! The contract reads (`read`, `read_many`, `values`, `time_range`), from the
//! attached source or a bound reader.

#[cfg(feature = "http")]
use super::DataBlockInfo;
#[cfg(not(target_arch = "wasm32"))]
use super::url_scheme;
use super::{IndexedChannelGroup, MdfIndex, Source, is_http_url};
use crate::error::MdfError;
#[cfg(feature = "http")]
use crate::fragments::{FragmentStore, RecordingRangeReader, merge_ranges_bridging};
use crate::io::ByteRangeReader;
#[cfg(any(feature = "http", not(target_arch = "wasm32")))]
use crate::io::check_resource_size;
#[cfg(not(target_arch = "wasm32"))]
use crate::io::{BorrowedSliceReader, MmapRangeReader};
#[cfg(feature = "http")]
use crate::io::{CachingRangeReader, HttpRangeReader};
use crate::parsing::decoder::DecodedValue;
use crate::signal::Signal;
use crate::types::{GroupRef, ReadOptions, TimeRange, Window, resolve_records, search_time_window};
use std::collections::HashMap;

/// Ranges recorded in one batched round that lie at most this far apart are
/// fetched as one request (mirrors `WINDOW_BRIDGE_BYTES` in the TS driver).
#[cfg(feature = "http")]
const BATCH_BRIDGE_BYTES: u64 = 4 * 1024;

/// Upper bound on the rounds of [`MdfIndex::batched_reads`].
#[cfg(feature = "http")]
const MAX_BATCH_ROUNDS: usize = 1_000;

/// Batched reads fetch a range larger than this as several concurrent
/// requests of at most this size (8 MiB): one connection to an object store
/// is far slower than several in parallel.
#[cfg(feature = "http")]
const PARALLEL_CHUNK_BYTES: u64 = 8 * 1024 * 1024;

/// Whole-channel URL reads fetch the batch at once (concurrently) only while
/// it needs at most this many bytes (256 MiB); larger reads stream one data
/// section at a time.
#[cfg(feature = "http")]
const BATCH_MEMORY_LIMIT: u64 = 256 * 1024 * 1024;

/// URL reader for streamed whole-channel reads: serves bytes already fetched
/// (deferred conversion blocks) from `store`, and fetches a range larger than
/// [`PARALLEL_CHUNK_BYTES`] as concurrent chunks.
#[cfg(feature = "http")]
struct ChunkedUrlReader {
    http: HttpRangeReader,
    store: FragmentStore,
}

#[cfg(feature = "http")]
impl ByteRangeReader for ChunkedUrlReader {
    type Error = MdfError;

    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
        if let crate::fragments::Coverage::Full(bytes) = self.store.assemble(offset, length)? {
            return Ok(bytes);
        }
        if length <= PARALLEL_CHUNK_BYTES {
            return self.http.read_range(offset, length);
        }
        let parts = self
            .http
            .read_ranges_parallel(&split_spans(vec![(offset, length)], PARALLEL_CHUNK_BYTES))?;
        let mut out = Vec::with_capacity(usize::try_from(length).unwrap_or(0));
        for part in parts {
            out.extend_from_slice(&part);
        }
        Ok(out)
    }
}

/// Split every `(offset, length)` span longer than `chunk` into consecutive
/// pieces of at most `chunk` bytes.
#[cfg(feature = "http")]
fn split_spans(spans: Vec<(u64, u64)>, chunk: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::with_capacity(spans.len());
    for (offset, length) in spans {
        let mut at = 0;
        while at < length {
            let take = chunk.min(length - at);
            out.push((offset + at, take));
            at += take;
        }
    }
    out
}

/// Reader over an index's attached [`Source`], for windowed reads.
pub(super) enum SourceReader {
    #[cfg(not(target_arch = "wasm32"))]
    File(MmapRangeReader),
    #[cfg(feature = "http")]
    Url(CachingRangeReader<HttpRangeReader>),
}

impl ByteRangeReader for SourceReader {
    type Error = MdfError;

    #[allow(unused_variables)]
    fn read_range(&mut self, offset: u64, length: u64) -> Result<Vec<u8>, MdfError> {
        match *self {
            #[cfg(not(target_arch = "wasm32"))]
            SourceReader::File(ref mut r) => r.read_range(offset, length),
            #[cfg(feature = "http")]
            SourceReader::Url(ref mut r) => r.read_range(offset, length),
        }
    }
}

/// Record windows resolved during one `read_many`, keyed by the time axis
/// searched (`None` for a record window) and the group's record count.
pub(super) type WindowCache = HashMap<(Option<(usize, usize)>, u64), (u64, u64)>;

/// Time axes decoded during one `read_many`, keyed by the master's
/// `(group, channel)` and the record window `(start, count)`.
pub(super) type AxisCache = HashMap<(usize, usize, u64, u64), Vec<f64>>;

/// A reader bound to an [`MdfIndex`] and a single byte-range data source.
///
/// Obtained from [`MdfIndex::open`] / [`MdfIndex::open_file`]. The source is
/// supplied once; afterwards channels are read by name. Reads of the same
/// channel re-fetch from the underlying source, so cache or memory-map the
/// source (e.g. [`MmapRangeReader`], [`CachingRangeReader`]) when reading many
/// channels.
pub struct MdfReader<'a, R: ByteRangeReader<Error = MdfError>> {
    index: &'a MdfIndex,
    reader: R,
}

impl<R: ByteRangeReader<Error = MdfError>> std::fmt::Debug for MdfReader<'_, R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MdfReader")
            .field("source", &self.index.source)
            .finish_non_exhaustive()
    }
}

impl<'a, R: ByteRangeReader<Error = MdfError>> MdfReader<'a, R> {
    /// The index this reader was opened against.
    pub fn index(&self) -> &MdfIndex {
        self.index
    }

    /// Mutable access to the underlying byte-range reader (e.g. to toggle
    /// [`CachingRangeReader::set_bypass`] or inspect request counters).
    pub fn reader_mut(&mut self) -> &mut R {
        &mut self.reader
    }

    /// Consume the reader, returning the underlying byte-range source.
    pub fn into_inner(self) -> R {
        self.reader
    }

    /// The data of attachment `index` — see [`MdfIndex::attachment_data`].
    pub fn attachment_data(&mut self, index: usize) -> Result<Vec<u8>, MdfError> {
        let entry = crate::attachment::embedded(self.index.attachment_entries()?, index)?;
        let stored = if entry.info.embedded_size == 0 {
            Vec::new()
        } else {
            self.reader.read_range(entry.data_offset, entry.info.embedded_size)?
        };
        crate::attachment::decode(&entry.info, stored)
    }

    /// Read a channel as a [`Signal`] — see [`MdfIndex::read`].
    pub fn read<'o>(&mut self, name: &str, options: impl Into<Option<&'o ReadOptions>>) -> Result<Signal, MdfError> {
        let default = ReadOptions::default();
        let options = options.into().unwrap_or(&default);
        let window = options.window()?;
        let (g, c) = self.index.locate_checked(name, options.group_ref())?;
        if window == Window::All {
            return self.read_signal(g, c, options.raw);
        }
        let (start, count) = self.index.resolve_window(g, c, window, &mut self.reader)?;
        read_signal_window(self.index, g, c, start, count, options.raw, &mut self.reader)
    }

    /// Read several channels at once — see [`MdfIndex::read_many`].
    pub fn read_many<'o, S: AsRef<str>>(
        &mut self,
        names: &[S],
        options: impl Into<Option<&'o ReadOptions>>,
    ) -> Result<Vec<Signal>, MdfError> {
        let default = ReadOptions::default();
        let options = options.into().unwrap_or(&default);
        let window = options.window()?;
        let targets = self.index.locate_all(names, options.group_ref())?;
        self.index.read_many_at(&targets, window, options.raw, &mut self.reader)
    }

    /// Read a numeric channel as plain `f64` values — see [`MdfIndex::values`].
    pub fn values<'o>(
        &mut self,
        name: &str,
        options: impl Into<Option<&'o ReadOptions>>,
    ) -> Result<Vec<f64>, MdfError> {
        let default = ReadOptions::default();
        let options = options.into().unwrap_or(&default);
        let window = options.window()?;
        let (g, c) = self.index.locate_checked(name, options.group_ref())?;
        if window == Window::All {
            return self
                .index
                .read_channel_values_as_f64(g, c, options.raw, &mut self.reader);
        }
        let (start, count) = self.index.resolve_window(g, c, window, &mut self.reader)?;
        self.index
            .values_f64_window(g, c, start, count, options.raw, &mut self.reader)
    }

    /// Rust-only: all samples of a channel as decoded values (no time axis),
    /// keeping text and byte values that `values` would turn into `NaN`.
    pub fn decoded_values(
        &mut self,
        name: &str,
        group: impl Into<GroupRef>,
    ) -> Result<Vec<Option<DecodedValue>>, MdfError> {
        let (g, c) = self.index.locate_checked(name, &group.into())?;
        self.index.read_channel_values(g, c, false, &mut self.reader)
    }

    /// First and last master (time) value of the group holding `name` — see
    /// [`MdfIndex::time_range`].
    pub fn time_range(&mut self, name: &str, group: impl Into<GroupRef>) -> Result<Option<TimeRange>, MdfError> {
        let (g, c) = self.index.locate_checked(name, &group.into())?;
        self.index.time_range_at(g, c, &mut self.reader)
    }

    fn read_signal(&mut self, g: usize, c: usize, raw: bool) -> Result<Signal, MdfError> {
        let channel = &self.index.channel_groups[g].channels[c];
        let (name, unit) = (channel.name.clone().unwrap_or_default(), channel.unit.clone());

        let values = self.index.read_channel_values(g, c, raw, &mut self.reader)?;
        let timestamps = match self.index.master_location(g, c) {
            Some((mg, m)) => {
                let axis = self.index.read_channel_values_as_f64(mg, m, false, &mut self.reader)?;
                self.index
                    .complete_axis(axis, (mg, m), g, values.len(), &mut self.reader)?
            }
            None => Vec::new(),
        };
        Ok(Signal {
            name,
            unit,
            timestamps,
            values,
        })
    }
}

/// Window read shared by [`MdfReader`] and the wasm fragment driver: records
/// `[start, start + count)` of `(g, c)` paired with the same window of its
/// time axis.
pub(crate) fn read_signal_window<R: ByteRangeReader<Error = MdfError>>(
    index: &MdfIndex,
    g: usize,
    c: usize,
    start: u64,
    count: u64,
    raw: bool,
    reader: &mut R,
) -> Result<Signal, MdfError> {
    let channel = &index.channel_groups[g].channels[c];
    let (name, unit) = (channel.name.clone().unwrap_or_default(), channel.unit.clone());
    let values = index.read_channel_values_window(g, c, start, count, raw, reader);
    // Read the master even when the values failed, so a probing reader
    // records both gaps in one pass. Like a full read, the master itself
    // carries no separate timestamps.
    let timestamps = match index.filled_master(g, c)? {
        Some((mg, m)) => index.values_f64_window(mg, m, start, count, false, reader)?,
        None => Vec::new(),
    };
    Ok(Signal {
        name,
        unit,
        timestamps,
        values: values?,
    })
}

impl MdfIndex {
    /// Records a window of the channel at `(g, c)` can select: those its group
    /// and its time axis both have (an empty time axis counts as none).
    fn window_records(&self, g: usize, c: usize) -> Result<u64, MdfError> {
        let own = self.records(&self.channel_groups[g])?.0;
        Ok(match self.master_location(g, c) {
            Some((mg, _)) if mg != g => match self.records(&self.channel_groups[mg])?.0 {
                0 => own,
                axis => own.min(axis),
            },
            _ => own,
        })
    }

    /// The location of the time axis if it has any records.
    fn filled_master(&self, g: usize, c: usize) -> Result<Option<(usize, usize)>, MdfError> {
        match self.master_location(g, c) {
            Some((mg, m)) if self.records(&self.channel_groups[mg])?.0 > 0 => Ok(Some((mg, m))),
            _ => Ok(None),
        }
    }

    pub(super) fn check_window(&self, group: &IndexedChannelGroup, start: u64, count: u64) -> Result<(), MdfError> {
        let records = self.records(group)?.0;
        match start.checked_add(count) {
            Some(end) if end <= records => Ok(()),
            _ => Err(MdfError::BlockSerializationError(format!(
                "record window starting at {start} for {count} records exceeds the group's {records} records"
            ))),
        }
    }

    /// `(group, channel)` of the time axis for `(g, c)`: its master, or the
    /// channel itself when it *is* the master.
    pub(super) fn time_axis_location(&self, g: usize, c: usize) -> Option<(usize, usize)> {
        match self.master_location(g, c) {
            Some(m) => Some(m),
            None => self
                .channel_groups
                .get(g)?
                .channels
                .get(c)?
                .is_master()
                .then_some((g, c)),
        }
    }

    /// Record window `(start, count)` of the group owning `(g, c)` whose
    /// master (time) values lie in `[t_start, t_end]` (either bound optional).
    ///
    /// The master must be non-decreasing, as MDF requires for a time master.
    /// It is searched rather than read (see [`search_time_window`], shared
    /// with the in-memory reader so both select the same records): each step reads 16
    /// single records, so a window is found in a handful of small reads
    /// (`log16(records)` rounds per bound). With a probing reader (the wasm
    /// fragment driver) both bounds' probes of a round are attempted before the
    /// first miss is returned, so every gap of the round is recorded at once.
    pub(crate) fn record_window_for_time<R: ByteRangeReader<Error = MdfError>>(
        &self,
        g: usize,
        c: usize,
        t_start: Option<f64>,
        t_end: Option<f64>,
        reader: &mut R,
    ) -> Result<(u64, u64), MdfError> {
        let (group, channel) = self.group_and_channel(g, c)?;
        let axis = match self.filled_master(g, c)? {
            None if channel.is_master() => Some((g, c)),
            axis => axis,
        };
        let Some((mg, m)) = axis else {
            // Same rule as the in-memory reader (`Mdf::record_window`): an
            // empty group selects nothing, otherwise a master is required.
            if self.records(group)?.0 == 0 {
                return Ok((0, 0));
            }
            return Err(MdfError::InvalidArgument(format!(
                "channel '{}' has no master (time) channel; cannot select by time",
                channel.name.as_deref().unwrap_or_default()
            )));
        };
        let (mgroup, mchannel) = self.group_and_channel(mg, m)?;
        let n = self.window_records(g, c)?;
        let conversion = self.resolve_conversion(mchannel, reader)?;
        search_time_window(n, t_start, t_end, |i| {
            Ok(self.window_values_f64(mgroup, mchannel, conversion.as_deref(), i, 1, reader)?[0])
        })
    }

    /// Bind this index to a byte-range source for reading sample data.
    ///
    /// The returned [`MdfReader`] borrows the index and owns `reader`; read
    /// values by channel name without re-supplying the source each time.
    pub fn open<R: ByteRangeReader<Error = MdfError>>(&self, reader: R) -> MdfReader<'_, R> {
        MdfReader { index: self, reader }
    }

    /// Bind this index to a local file (via memory map) for reading.
    ///
    /// Convenience wrapper around [`MdfIndex::open`] using [`MmapRangeReader`].
    /// Not available on `wasm32-unknown-unknown`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_file(&self, path: &str) -> Result<MdfReader<'_, MmapRangeReader>, MdfError> {
        Ok(self.open(MmapRangeReader {
            mmap: self.map_source_file(path)?,
        }))
    }

    /// Read a channel as a [`Signal`]: its values (conversions applied,
    /// `None` = invalid sample) paired with the group's time axis. For the
    /// master channel itself `timestamps` is empty.
    ///
    /// This is the lazy read path: bytes are fetched from the attached
    /// [`Source`] now, not at index build time. Errors with
    /// [`MdfError::ChannelNotFound`] if no such channel exists, or if no
    /// source is attached (see [`set_source`](Self::set_source)).
    ///
    /// `options` is `None` for the whole channel, or a [`ReadOptions`] with a
    /// group filter and/or a time or record window. A window fetches only the
    /// selected records: a time window is located by searching the master
    /// channel (a few single-record reads), not by downloading it.
    pub fn read<'o>(&self, name: &str, options: impl Into<Option<&'o ReadOptions>>) -> Result<Signal, MdfError> {
        let default = ReadOptions::default();
        let options = options.into().unwrap_or(&default);
        let window = options.window()?;
        let (g, c) = self.locate_checked(name, options.group_ref())?;
        // Over a URL the channel and its time axis are fetched concurrently.
        #[cfg(feature = "http")]
        if let Source::Url(url) = self.require_source()? {
            let mut signals = self.read_many_url(url, &[(g, c)], window, options.raw)?;
            return signals
                .pop()
                .ok_or_else(|| MdfError::BlockSerializationError("no signal read".to_string()));
        }
        if window == Window::All {
            return self.read_signal(g, c, options.raw);
        }
        let mut reader = self.source_reader(g, c, options.raw, true)?;
        let (start, count) = self.resolve_window_via(g, c, window, &mut reader)?;
        read_signal_window(self, g, c, start, count, options.raw, &mut reader)
    }

    /// Read several channels at once, with the same `options` for all of
    /// them: one [`Signal`] per name, in the order given.
    ///
    /// Equivalent to calling [`read`](Self::read) for each name, but each
    /// time axis shared by several of the channels is fetched and decoded
    /// once (in a column-oriented file every signal of a source group shares
    /// one), a time window is searched once per time axis, and over a URL
    /// every byte range of the whole batch is fetched concurrently. Errors
    /// with [`MdfError::ChannelNotFound`] — before fetching anything — if any
    /// name is unknown.
    pub fn read_many<'o, S: AsRef<str>>(
        &self,
        names: &[S],
        options: impl Into<Option<&'o ReadOptions>>,
    ) -> Result<Vec<Signal>, MdfError> {
        let default = ReadOptions::default();
        let options = options.into().unwrap_or(&default);
        let window = options.window()?;
        let targets = self.locate_all(names, options.group_ref())?;
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        #[cfg(all(target_arch = "wasm32", not(feature = "http")))]
        let _ = window;
        match self.require_source()? {
            #[cfg(not(target_arch = "wasm32"))]
            Source::File(path) => {
                let mmap = self.map_source_file(path)?;
                if window == Window::All {
                    return self.read_many_from_slice(&targets, options.raw, &mmap);
                }
                self.read_many_at(&targets, window, options.raw, &mut MmapRangeReader { mmap })
            }
            #[cfg(target_arch = "wasm32")]
            Source::File(_) => Err(MdfError::BlockSerializationError(
                "file sources are not available on wasm32".to_string(),
            )),
            #[cfg(feature = "http")]
            Source::Url(url) => self.read_many_url(url, &targets, window, options.raw),
        }
    }

    /// Read a numeric channel as plain `f64` values (no timestamps).
    /// Conversions are applied; invalid and non-numeric samples are `NaN`.
    /// `options` as for [`read`](Self::read).
    pub fn values<'o>(&self, name: &str, options: impl Into<Option<&'o ReadOptions>>) -> Result<Vec<f64>, MdfError> {
        let default = ReadOptions::default();
        let options = options.into().unwrap_or(&default);
        let window = options.window()?;
        let (g, c) = self.locate_checked(name, options.group_ref())?;
        if window == Window::All {
            return self.read_values_f64_via_source(g, c, options.raw);
        }
        // Over a URL the window is located and fetched in batched rounds of
        // concurrent requests, as `read` does — not one block at a time.
        #[cfg(feature = "http")]
        if let Source::Url(url) = self.require_source()? {
            return self.values_window_url(url, g, c, window, options.raw, BATCH_MEMORY_LIMIT);
        }
        let mut reader = self.source_reader(g, c, options.raw, false)?;
        let (start, count) = self.resolve_window_via(g, c, window, &mut reader)?;
        self.values_f64_window(g, c, start, count, options.raw, &mut reader)
    }

    /// Windowed [`values`](Self::values) over a URL: deferred conversions
    /// (the channel's, unless `raw`, and the time axis a time window
    /// searches) are fetched first through a small read-ahead cache, the
    /// window is located in [`batched_reads_seeded`](Self::batched_reads_seeded)
    /// rounds, and its records are then fetched as one round of concurrent
    /// requests — or, above `batch_limit` bytes, streamed one data section at
    /// a time.
    #[cfg(feature = "http")]
    fn values_window_url(
        &self,
        url: &str,
        g: usize,
        c: usize,
        window: Window,
        raw: bool,
        batch_limit: u64,
    ) -> Result<Vec<f64>, MdfError> {
        let mut cached = CachingRangeReader::with_chunk_size(self.http_source(url)?, 64 * 1024);
        if self.file_size > 0 {
            cached.set_known_size(self.file_size);
        }
        let time_window = matches!(window, Window::Time(..));
        let deferred = self.deferred_conversions(&[(g, c)], raw, false, time_window);
        self.prime_conversions(&deferred, &mut cached)?;
        let (mut http, fetched) = cached.into_parts();
        let mut store = FragmentStore::from_pairs(fetched)?;
        let (start, count) =
            self.batched_reads_seeded(&mut http, &mut store, |r| self.resolve_window(g, c, window, r))?;

        let group = &self.channel_groups[g];
        // Only sizes the read: a byte-less group (a virtual master) fetches
        // nothing, as in `window_read_bytes`.
        let record = Self::checked_record_size(group).unwrap_or(0) as u64;
        let vlsd: u64 = group.channels[c].vlsd_data_blocks.iter().map(|b| b.size).sum();
        if count.saturating_mul(record).saturating_add(vlsd) > batch_limit {
            let mut reader = ChunkedUrlReader { http, store };
            return self.values_f64_window(g, c, start, count, raw, &mut reader);
        }
        self.batched_reads_seeded(&mut http, &mut store, |r| {
            self.values_f64_window(g, c, start, count, raw, r)
        })
    }

    /// First and last master (time) value of the group holding `name`, or
    /// `None` for an empty group. Reads just two records. Errors if the group
    /// has no master channel.
    pub fn time_range(&self, name: &str, group: impl Into<GroupRef>) -> Result<Option<TimeRange>, MdfError> {
        let (g, c) = self.locate_checked(name, &group.into())?;
        // Over a URL only the master is read (in batched rounds), so skip
        // `source_reader`, which would also fetch channel `c`'s conversion.
        #[cfg(feature = "http")]
        if let Source::Url(url) = self.require_source()? {
            let mut http = self.http_source(url)?;
            return self.batched_reads(&mut http, |r| self.time_range_at(g, c, r));
        }
        // Only a file source is left here; `raw` would only matter for a URL.
        let mut reader = self.source_reader(g, c, false, true)?;
        self.time_range_at(g, c, &mut reader)
    }

    /// [`resolve_window`](Self::resolve_window) over a [`SourceReader`]: a
    /// time window over a URL is searched in batched rounds (see
    /// [`batched_reads`](Self::batched_reads)) instead of one blocking
    /// request per probe.
    fn resolve_window_via(
        &self,
        g: usize,
        c: usize,
        window: Window,
        reader: &mut SourceReader,
    ) -> Result<(u64, u64), MdfError> {
        match (window, reader) {
            #[cfg(feature = "http")]
            (Window::Time(..), SourceReader::Url(cached)) => {
                self.batched_reads(cached.inner_mut(), |r| self.resolve_window(g, c, window, r))
            }
            (_, reader) => self.resolve_window(g, c, window, reader),
        }
    }

    /// Run `op` against the bytes fetched so far, recording every range it
    /// could not read; fetch all of them **concurrently**, and run it again
    /// until it needs nothing more — the native twin of the wasm gap loop
    /// (`js/src/mdf-index.ts`). A time-window search then costs
    /// ~`log16(records)` rounds of parallel requests instead of one blocking
    /// round-trip per probed record (and per data-block header).
    #[cfg(feature = "http")]
    fn batched_reads<T>(
        &self,
        http: &mut HttpRangeReader,
        op: impl FnMut(&mut RecordingRangeReader<'_>) -> Result<T, MdfError>,
    ) -> Result<T, MdfError> {
        self.batched_reads_seeded(http, &mut FragmentStore::new(), op)
    }

    /// [`batched_reads`](Self::batched_reads) starting from bytes already
    /// fetched (`store`). Large gaps are split into
    /// [`PARALLEL_CHUNK_BYTES`] pieces so one big signal is also fetched over
    /// several connections at once.
    #[cfg(feature = "http")]
    fn batched_reads_seeded<T>(
        &self,
        http: &mut HttpRangeReader,
        store: &mut FragmentStore,
        mut op: impl FnMut(&mut RecordingRangeReader<'_>) -> Result<T, MdfError>,
    ) -> Result<T, MdfError> {
        for _ in 0..MAX_BATCH_ROUNDS {
            let mut recorder = RecordingRangeReader {
                store: &*store,
                misses: Vec::new(),
                whole_request: true,
            };
            let result = op(&mut recorder);
            let misses = std::mem::take(&mut recorder.misses);
            if misses.is_empty() {
                return result;
            }
            let spans = split_spans(merge_ranges_bridging(misses, BATCH_BRIDGE_BYTES), PARALLEL_CHUNK_BYTES);
            let fetched = http.read_ranges_parallel(&spans)?;
            for ((offset, _), bytes) in spans.iter().zip(fetched) {
                store.push(*offset, bytes)?;
            }
        }
        Err(MdfError::BlockSerializationError(
            "batched read did not converge; the index or source may be inconsistent".to_string(),
        ))
    }

    /// The original data of attachment `index` (a position in
    /// [`attachments`](Self::attachments)), read through the attached source:
    /// decompressed when stored compressed and checked against its MD5
    /// checksum. Fails with `InvalidArgument` for an index out of range or an
    /// attachment that only references an external file.
    pub fn attachment_data(&self, index: usize) -> Result<Vec<u8>, MdfError> {
        let entry = crate::attachment::embedded(self.attachment_entries()?, index)?;
        let (offset, length) = (entry.data_offset, entry.info.embedded_size);
        if offset.checked_add(length).is_none_or(|end| end > self.file_size) {
            return Err(MdfError::BlockSerializationError(format!(
                "attachment {index} lies outside the indexed file"
            )));
        }
        let stored = match self.require_source()? {
            #[cfg(not(target_arch = "wasm32"))]
            Source::File(path) => {
                let mmap = self.map_source_file(path)?;
                BorrowedSliceReader { data: &mmap }.read_range(offset, length)?
            }
            #[cfg(target_arch = "wasm32")]
            Source::File(_) => Err(MdfError::BlockSerializationError(
                "file sources are not available on wasm32".to_string(),
            ))?,
            #[cfg(feature = "http")]
            Source::Url(url) => {
                if length == 0 {
                    Vec::new()
                } else {
                    self.http_source(url)?.read_range(offset, length)?
                }
            }
        };
        crate::attachment::decode(&entry.info, stored)
    }

    /// A [`Signal`] for channel `(g, c)` from its decoded parts.
    fn make_signal(&self, g: usize, c: usize, timestamps: Vec<f64>, values: Vec<Option<DecodedValue>>) -> Signal {
        let channel = &self.channel_groups[g].channels[c];
        Signal {
            name: channel.name.clone().unwrap_or_default(),
            unit: channel.unit.clone(),
            timestamps,
            values,
        }
    }

    /// `read_many` of whole channels from an in-memory file (a mapped file
    /// source): the same decoding as [`read`](Self::read), each time axis once.
    #[cfg(not(target_arch = "wasm32"))]
    fn read_many_from_slice(
        &self,
        targets: &[(usize, usize)],
        raw: bool,
        data: &[u8],
    ) -> Result<Vec<Signal>, MdfError> {
        let mut axes: HashMap<(usize, usize), Vec<f64>> = HashMap::new();
        let mut out = Vec::with_capacity(targets.len());
        for &(g, c) in targets {
            let values = self.read_channel_values_from_slice(g, c, raw, data)?;
            let timestamps = match self.master_location(g, c) {
                Some(m) => match axes.get(&m) {
                    Some(axis) => axis.clone(),
                    None => {
                        let axis = self.read_channel_values_from_slice_as_f64(m.0, m.1, false, data)?;
                        axes.insert(m, axis.clone());
                        axis
                    }
                },
                None => Vec::new(),
            };
            out.push(self.make_signal(g, c, timestamps, values));
        }
        Ok(out)
    }

    /// `read_many` over any byte-range reader — the shared core of the URL,
    /// wasm-fragment and [`MdfReader`] paths.
    ///
    /// With a probing reader
    /// ([`RecordingRangeReader`](crate::fragments::RecordingRangeReader))
    /// every channel is attempted even after one fails, so the gaps of the
    /// whole batch are recorded in one pass, and the first error is
    /// returned; any other reader stops at the first error. Within the call, a window is resolved once per time axis and
    /// each time axis (or its window) is decoded once.
    pub(crate) fn read_many_at<R: ByteRangeReader<Error = MdfError>>(
        &self,
        targets: &[(usize, usize)],
        window: Window,
        raw: bool,
        reader: &mut R,
    ) -> Result<Vec<Signal>, MdfError> {
        let mut windows = WindowCache::new();
        let mut axes = AxisCache::new();
        let mut out = Vec::with_capacity(targets.len());
        let mut first_error = None;
        for &(g, c) in targets {
            match self.read_one_at(g, c, window, raw, reader, &mut windows, &mut axes) {
                Ok(signal) => out.push(signal),
                // Only a probing reader gains from going on (it records the
                // remaining channels' gaps); any other reader stops here, as a
                // loop of `read` would.
                Err(e) if reader.is_probing() => {
                    first_error.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    /// One channel of [`read_many_at`](Self::read_many_at): the same reads
    /// as [`read`](Self::read) (`read_signal` / [`read_signal_window`]), with
    /// resolved windows and time axes shared through the two caches.
    #[allow(clippy::too_many_arguments)]
    fn read_one_at<R: ByteRangeReader<Error = MdfError>>(
        &self,
        g: usize,
        c: usize,
        window: Window,
        raw: bool,
        reader: &mut R,
        windows: &mut WindowCache,
        axes: &mut AxisCache,
    ) -> Result<Signal, MdfError> {
        let master = self.master_location(g, c);
        if window == Window::All {
            let values = self.read_channel_values(g, c, raw, reader);
            // Read the time axis even when the values failed, so a probing
            // reader records both gaps in one pass.
            let timestamps = match master {
                Some((mg, m)) => Self::cached_axis(axes, (mg, m, 0, u64::MAX), || {
                    self.read_channel_values_as_f64(mg, m, false, reader)
                }),
                None => Ok(Vec::new()),
            };
            // The channel's own error first, as `read` reports it.
            let values = values?;
            let timestamps = match master {
                Some(axis) => self.complete_axis(timestamps?, axis, g, values.len(), reader)?,
                None => timestamps?,
            };
            return Ok(self.make_signal(g, c, timestamps, values));
        }
        let (start, count) = self.cached_window(g, c, window, reader, windows)?;
        let values = self.read_channel_values_window(g, c, start, count, raw, reader);
        let timestamps = match self.filled_master(g, c)? {
            Some((mg, m)) => Self::cached_axis(axes, (mg, m, start, count), || {
                self.values_f64_window(mg, m, start, count, false, reader)
            }),
            None => Ok(Vec::new()),
        };
        let values = values?;
        Ok(self.make_signal(g, c, timestamps?, values))
    }

    /// [`resolve_window`](Self::resolve_window) through `cache`: a time window
    /// depends on the time axis searched, a record window only on the
    /// group's record count.
    fn cached_window<R: ByteRangeReader<Error = MdfError>>(
        &self,
        g: usize,
        c: usize,
        window: Window,
        reader: &mut R,
        cache: &mut WindowCache,
    ) -> Result<(u64, u64), MdfError> {
        let axis = match window {
            Window::Time(..) => self.time_axis_location(g, c),
            _ => None,
        };
        let key = (axis, self.window_records(g, c)?);
        if let Some(&resolved) = cache.get(&key) {
            return Ok(resolved);
        }
        let resolved = self.resolve_window(g, c, window, reader)?;
        cache.insert(key, resolved);
        Ok(resolved)
    }

    /// Bring the full time axis `axis` of `(mg, m)` to `records` samples. A
    /// virtual axis counts its records from the data block sizes in the index,
    /// which a range-reader build derives from the cycle count; when that is
    /// wrong, the values read from group `g` tell the true number.
    fn complete_axis<R: ByteRangeReader<Error = MdfError>>(
        &self,
        mut axis: Vec<f64>,
        (mg, m): (usize, usize),
        g: usize,
        records: usize,
        reader: &mut R,
    ) -> Result<Vec<f64>, MdfError> {
        let (group, channel) = self.group_and_channel(mg, m)?;
        if channel.is_virtual() && axis.len() < records && (mg == g || group.record_count >= records as u64) {
            let conversion = self.read_conversion(channel, reader, false)?;
            let missing = Self::apply_to_indices(axis.len() as u64..records as u64, conversion.as_deref())?;
            axis.extend(Self::vlsd_values_to_f64(missing));
        }
        Ok(axis)
    }

    fn cached_axis(
        axes: &mut AxisCache,
        key: (usize, usize, u64, u64),
        decode: impl FnOnce() -> Result<Vec<f64>, MdfError>,
    ) -> Result<Vec<f64>, MdfError> {
        if let Some(axis) = axes.get(&key) {
            return Ok(axis.clone());
        }
        let axis = decode()?;
        axes.insert(key, axis.clone());
        Ok(axis)
    }

    /// `read_many` over a URL: deferred conversions are fetched first through
    /// a small read-ahead cache (a `##CC` block and the blocks it references
    /// usually sit together, so this costs one request instead of one round
    /// per chain level), then every data range of the batch — channels and
    /// time axes — is fetched concurrently in [`batched_reads_seeded`]
    /// rounds (one round for whole channels; a few more to search a time
    /// window).
    ///
    /// [`batched_reads_seeded`]: Self::batched_reads_seeded
    #[cfg(feature = "http")]
    fn read_many_url(
        &self,
        url: &str,
        targets: &[(usize, usize)],
        window: Window,
        raw: bool,
    ) -> Result<Vec<Signal>, MdfError> {
        self.read_many_url_limited(url, targets, window, raw, BATCH_MEMORY_LIMIT)
    }

    /// [`read_many_url`](Self::read_many_url) with the size above which
    /// whole channels are streamed instead of fetched as one batch.
    #[cfg(feature = "http")]
    fn read_many_url_limited(
        &self,
        url: &str,
        targets: &[(usize, usize)],
        window: Window,
        raw: bool,
        batch_limit: u64,
    ) -> Result<Vec<Signal>, MdfError> {
        let mut cached = CachingRangeReader::with_chunk_size(self.http_source(url)?, 64 * 1024);
        if self.file_size > 0 {
            cached.set_known_size(self.file_size);
        }
        let time_window = matches!(window, Window::Time(..));
        let deferred = self.deferred_conversions(targets, raw, true, time_window);
        self.prime_conversions(&deferred, &mut cached)?;
        let (mut http, fetched) = cached.into_parts();
        let mut store = FragmentStore::from_pairs(fetched)?;
        let bytes = if window == Window::All {
            self.whole_read_bytes(targets)
        } else {
            // Locate every window first (a few rounds of single-record
            // probes), to know how much the read itself will fetch.
            // A failure here is left to the read below — the streaming
            // path, a plain sequential read that keeps memory bounded and
            // reports the channels' errors in the same order as a loop of
            // `read`.
            match self.batched_reads_seeded(&mut http, &mut store, |r| self.resolve_windows(targets, window, r)) {
                Ok(resolved) => self.window_read_bytes(targets, &resolved),
                Err(_) => u64::MAX,
            }
        };
        if bytes > batch_limit {
            // Too much to hold at once: stream channel by channel (one
            // section in memory at a time), each large section still fetched
            // as concurrent chunks; time axes are still read once, and the
            // window probes are served from the bytes already fetched.
            let mut reader = ChunkedUrlReader { http, store };
            return self.read_many_at(targets, window, raw, &mut reader);
        }
        self.batched_reads_seeded(&mut http, &mut store, |r| self.read_many_at(targets, window, raw, r))
    }

    /// The record window `(start, count)` of every target, resolved as
    /// [`read_many_at`](Self::read_many_at) does (once per time axis). Every
    /// target is attempted, so a probing reader records all probes of a round.
    #[cfg(feature = "http")]
    fn resolve_windows<R: ByteRangeReader<Error = MdfError>>(
        &self,
        targets: &[(usize, usize)],
        window: Window,
        reader: &mut R,
    ) -> Result<Vec<(u64, u64)>, MdfError> {
        let mut cache = WindowCache::new();
        let mut out = Vec::with_capacity(targets.len());
        let mut first_error = None;
        for &(g, c) in targets {
            match self.cached_window(g, c, window, reader, &mut cache) {
                Ok(resolved) => out.push(resolved),
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    /// Upper bound of the bytes a windowed `read_many` fetches once its
    /// windows are resolved: the selected records of every group involved
    /// (each group once, at its widest window) plus the `##SD` streams of
    /// VLSD channels.
    #[cfg(feature = "http")]
    fn window_read_bytes(&self, targets: &[(usize, usize)], resolved: &[(u64, u64)]) -> u64 {
        let mut records: std::collections::BTreeMap<usize, u64> = std::collections::BTreeMap::new();
        let mut total = 0u64;
        for (&(g, c), &(_, count)) in targets.iter().zip(resolved) {
            for group in std::iter::once(g).chain(self.master_location(g, c).map(|(mg, _)| mg)) {
                let widest = records.entry(group).or_default();
                *widest = (*widest).max(count);
            }
            let channel = &self.channel_groups[g].channels[c];
            total = total.saturating_add(
                channel
                    .vlsd_data_blocks
                    .iter()
                    .fold(0u64, |s, b| s.saturating_add(Self::block_memory(b))),
            );
        }
        records.into_iter().fold(total, |sum, (g, count)| {
            let group = &self.channel_groups[g];
            if group
                .data_blocks
                .iter()
                .chain(&group.invalidation_blocks)
                .any(|b| b.is_compressed)
            {
                // A window fetches and inflates every compressed block it
                // touches whole: count the group whole.
                return group
                    .data_blocks
                    .iter()
                    .chain(&group.invalidation_blocks)
                    .fold(sum, |s, b| s.saturating_add(Self::block_memory(b)));
            }
            let record = Self::checked_record_size(group).unwrap_or(0) as u64;
            sum.saturating_add(count.saturating_mul(record))
        })
    }

    /// Bytes a whole-channel `read_many` of `targets` fetches: every data
    /// block of their groups and of their time groups (each group once),
    /// plus the `##SD` streams of VLSD channels.
    #[cfg(feature = "http")]
    fn whole_read_bytes(&self, targets: &[(usize, usize)]) -> u64 {
        let mut groups = std::collections::BTreeSet::new();
        let mut total = 0u64;
        for &(g, c) in targets {
            groups.insert(g);
            if let Some((mg, _)) = self.master_location(g, c) {
                groups.insert(mg);
            }
            let channel = &self.channel_groups[g].channels[c];
            total = total.saturating_add(
                channel
                    .vlsd_data_blocks
                    .iter()
                    .fold(0u64, |s, b| s.saturating_add(Self::block_memory(b))),
            );
        }
        groups
            .iter()
            .flat_map(|&g| {
                self.channel_groups[g]
                    .data_blocks
                    .iter()
                    .chain(&self.channel_groups[g].invalidation_blocks)
            })
            .fold(total, |sum, b| sum.saturating_add(Self::block_memory(b)))
    }

    /// Bytes a read of block `b` holds: its stored bytes, plus the inflated
    /// data of a `##DZ` block.
    #[cfg(feature = "http")]
    fn block_memory(b: &DataBlockInfo) -> u64 {
        b.size.saturating_add(b.uncompressed_size.unwrap_or(0))
    }

    /// Records `[start, start + count)` a window selects in the group of `(g, c)`.
    pub(crate) fn resolve_window<R: ByteRangeReader<Error = MdfError>>(
        &self,
        g: usize,
        c: usize,
        window: Window,
        reader: &mut R,
    ) -> Result<(u64, u64), MdfError> {
        let total = self.window_records(g, c)?;
        match window {
            Window::All => Ok((0, self.records(&self.channel_groups[g])?.0)),
            Window::Records(start, count) => resolve_records(start, count, total),
            Window::Time(t_start, t_end) => self.record_window_for_time(g, c, t_start, t_end, reader),
        }
    }

    /// `f64` values of records `[start, start + count)` of `(g, c)`.
    pub(crate) fn values_f64_window<R: ByteRangeReader<Error = MdfError>>(
        &self,
        g: usize,
        c: usize,
        start: u64,
        count: u64,
        raw: bool,
        reader: &mut R,
    ) -> Result<Vec<f64>, MdfError> {
        // Straight to f64: the same values as `read_channel_values_window`
        // mapped through `decoded_opt_to_f64`, without the `DecodedValue`s.
        let (group, channel) = self.group_and_channel(g, c)?;
        self.check_window(group, start, count)?;
        let conversion = self.read_conversion(channel, reader, raw)?;
        self.window_values_f64(group, channel, conversion.as_deref(), start, count, reader)
    }

    /// First and last value of the time axis of `(g, c)` (two single-record reads).
    pub(crate) fn time_range_at<R: ByteRangeReader<Error = MdfError>>(
        &self,
        g: usize,
        c: usize,
        reader: &mut R,
    ) -> Result<Option<TimeRange>, MdfError> {
        let Some((mg, m)) = self.time_axis_location(g, c) else {
            if self.records(&self.channel_groups[g])?.0 == 0 {
                return Ok(None);
            }
            let name = self.channel_groups[g].channels[c].name.clone().unwrap_or_default();
            return Err(MdfError::InvalidArgument(format!(
                "channel '{name}' has no master (time) channel"
            )));
        };
        let n = self.records(&self.channel_groups[mg])?.0;
        if n == 0 {
            return Ok(None);
        }
        let first = self.values_f64_window(mg, m, 0, 1, false, reader);
        // Attempt the second read even when the first failed, so a probing
        // reader records both gaps in one pass.
        let last = self.values_f64_window(mg, m, n - 1, 1, false, reader)?;
        Ok(Some(TimeRange {
            start: first?[0],
            end: last[0],
        }))
    }

    /// Memory-map a file source, naming it in the error when it cannot be
    /// opened and refusing it when its size differs from the indexed file.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn map_source_file(&self, path: &str) -> Result<memmap2::Mmap, MdfError> {
        if is_http_url(path) {
            #[cfg(not(feature = "http"))]
            return Err(MdfError::InvalidArgument(format!(
                "'{path}' is a URL, but mf4-rs was built without the `http` feature"
            )));
            #[cfg(feature = "http")]
            return Err(MdfError::InvalidArgument(format!(
                "'{path}' is a URL, not a local file: attach URLs with `set_source` or build the \
                 index with `from_url`"
            )));
        }
        if let Some(scheme) = url_scheme(path) {
            return Err(MdfError::InvalidArgument(format!(
                "unsupported source '{path}': {scheme}:// URLs cannot be read directly — use a \
                 local file path or an http(s):// URL (e.g. a presigned S3 / GCS / Azure URL)"
            )));
        }
        let file = std::fs::File::open(path).map_err(|e| {
            MdfError::IOError(std::io::Error::new(
                e.kind(),
                format!("cannot open source '{path}': {e}"),
            ))
        })?;
        let mmap = crate::mapping::map(&file).map_err(MdfError::IOError)?;
        check_resource_size(path, self.file_size, mmap.len() as u64)?;
        Ok(mmap)
    }

    /// An HTTP reader for a URL source that checks every response against
    /// the indexed file size.
    #[cfg(feature = "http")]
    pub(super) fn http_source(&self, url: &str) -> Result<HttpRangeReader, MdfError> {
        let mut http = HttpRangeReader::new(url)?;
        if self.file_size > 0 {
            http.expect_size(self.file_size);
        }
        Ok(http)
    }

    /// A byte-range reader over the attached source, with the conversion of
    /// `(g, c)` resolved up front for URL sources (unless `raw`).
    /// `with_master`: the read decodes the time axis through this reader (a
    /// signal), so the master's conversion is primed too. A URL time-window
    /// search runs through `batched_reads`, which bypasses this cache.
    fn source_reader(&self, g: usize, c: usize, raw: bool, with_master: bool) -> Result<SourceReader, MdfError> {
        let _ = (g, c, raw, with_master);
        match self.require_source()? {
            #[cfg(not(target_arch = "wasm32"))]
            Source::File(path) => Ok(SourceReader::File(MmapRangeReader {
                mmap: self.map_source_file(path)?,
            })),
            #[cfg(target_arch = "wasm32")]
            Source::File(_) => Err(MdfError::BlockSerializationError(
                "file sources are not available on wasm32".to_string(),
            )),
            #[cfg(feature = "http")]
            Source::Url(url) => {
                let http = self.http_source(url)?;
                Ok(SourceReader::Url(self.url_reader_with_conversion(
                    http,
                    g,
                    c,
                    raw,
                    with_master,
                )?))
            }
        }
    }

    /// Decode a channel + its group master from the attached source.
    fn read_signal(&self, g: usize, c: usize, raw: bool) -> Result<Signal, MdfError> {
        let channel = &self.channel_groups[g].channels[c];
        let (name, unit) = (channel.name.clone().unwrap_or_default(), channel.unit.clone());

        // A file source is mapped once for the values and the time axis.
        #[cfg(not(target_arch = "wasm32"))]
        #[allow(irrefutable_let_patterns)] // `File` is the only source without `http`
        if let Source::File(path) = self.require_source()? {
            let mmap = self.map_source_file(path)?;
            let values = self.read_channel_values_from_slice(g, c, raw, &mmap)?;
            let timestamps = match self.master_location(g, c) {
                Some((mg, m)) => self.read_channel_values_from_slice_as_f64(mg, m, false, &mmap)?,
                None => Vec::new(),
            };
            return Ok(Signal {
                name,
                unit,
                timestamps,
                values,
            });
        }

        let values = self.read_values_via_source(g, c, raw)?;
        let timestamps = match self.master_location(g, c) {
            Some((mg, m)) => self.read_values_f64_via_source(mg, m, false)?,
            None => Vec::new(),
        };

        Ok(Signal {
            name,
            unit,
            timestamps,
            values,
        })
    }

    /// Wrap `http` for a value read of `(g, c)`: a deferred conversion is
    /// fetched first through a small (64 KiB) read-ahead cache — the `##CC`
    /// block and the text/conversion blocks it references usually sit next to
    /// each other, so this costs one request instead of one per block — then
    /// the cache switches to bypass mode so the bulk data is streamed directly
    /// (cached conversion bytes are still served from memory).
    ///
    /// A `raw` read skips the channel's conversion. `with_master` also primes
    /// the group master's, for reads that decode the time axis through this
    /// reader (windows, signals): otherwise a raw read would resolve it later
    /// in bypass mode, one sequential request per block.
    #[cfg(feature = "http")]
    fn url_reader_with_conversion(
        &self,
        http: HttpRangeReader,
        g: usize,
        c: usize,
        raw: bool,
        with_master: bool,
    ) -> Result<CachingRangeReader<HttpRangeReader>, MdfError> {
        let mut cached = CachingRangeReader::with_chunk_size(http, 64 * 1024);
        if self.file_size > 0 {
            cached.set_known_size(self.file_size);
        }
        let deferred = self.deferred_conversions(&[(g, c)], raw, with_master, false);
        self.prime_conversions(&deferred, &mut cached)?;
        cached.set_bypass(true);
        Ok(cached)
    }

    /// Resolve the attached [`Source`], erroring with a helpful message if none.
    pub(super) fn require_source(&self) -> Result<&Source, MdfError> {
        let source = self.source.as_ref().ok_or_else(|| {
            MdfError::BlockSerializationError(
                "no data source attached to index; build with from_file/from_url or call set_source".to_string(),
            )
        })?;
        #[cfg(not(feature = "http"))]
        {
            let Source::File(path) = source;
            if is_http_url(path) {
                return Err(MdfError::InvalidArgument(format!(
                    "'{path}' is a URL, but mf4-rs was built without the `http` feature"
                )));
            }
        }
        Ok(source)
    }

    /// Read one channel's decoded values lazily through the attached source.
    pub(crate) fn read_values_via_source(
        &self,
        g: usize,
        c: usize,
        raw: bool,
    ) -> Result<Vec<Option<DecodedValue>>, MdfError> {
        #[cfg(target_arch = "wasm32")]
        let _ = (g, c, raw);
        match self.require_source()? {
            #[cfg(not(target_arch = "wasm32"))]
            Source::File(path) => {
                let mmap = self.map_source_file(path)?;
                self.read_channel_values_from_slice(g, c, raw, &mmap)
            }
            #[cfg(target_arch = "wasm32")]
            Source::File(_) => Err(MdfError::BlockSerializationError(
                "file sources are not available on wasm32".to_string(),
            )),
            #[cfg(feature = "http")]
            Source::Url(url) => {
                let http = self.http_source(url)?;
                let mut cached = self.url_reader_with_conversion(http, g, c, raw, false)?;
                self.read_channel_values(g, c, raw, &mut cached)
            }
        }
    }

    /// Read one channel's values as `f64` lazily through the attached source.
    pub(crate) fn read_values_f64_via_source(&self, g: usize, c: usize, raw: bool) -> Result<Vec<f64>, MdfError> {
        #[cfg(target_arch = "wasm32")]
        let _ = (g, c, raw);
        match self.require_source()? {
            #[cfg(not(target_arch = "wasm32"))]
            Source::File(path) => {
                let mmap = self.map_source_file(path)?;
                self.read_channel_values_from_slice_as_f64(g, c, raw, &mmap)
            }
            #[cfg(target_arch = "wasm32")]
            Source::File(_) => Err(MdfError::BlockSerializationError(
                "file sources are not available on wasm32".to_string(),
            )),
            #[cfg(feature = "http")]
            Source::Url(url) => {
                let http = self.http_source(url)?;
                let mut cached = self.url_reader_with_conversion(http, g, c, raw, false)?;
                self.read_channel_values_as_f64(g, c, raw, &mut cached)
            }
        }
    }
}

#[cfg(all(test, feature = "http"))]
mod url_read_tests {
    use super::{DataBlockInfo, MdfIndex, Window};
    use crate::fragments::{FragmentStore, RecordingRangeReader};
    use crate::{ColumnData, Mdf, MdfWriter, ReadOptions};
    use std::io::{BufRead, BufReader, Write};
    use std::sync::Arc;

    /// Thread-per-connection server honouring single `Range` requests.
    fn serve(bytes: Vec<u8>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/f.mf4", listener.local_addr().unwrap());
        let bytes = Arc::new(bytes);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let bytes = bytes.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut stream = stream;
                    loop {
                        let mut range = None;
                        let mut line = String::new();
                        loop {
                            line.clear();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                return;
                            }
                            if line == "\r\n" {
                                break;
                            }
                            if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                                let (a, b) = v.trim().split_once('-').unwrap();
                                range = Some((a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()));
                            }
                        }
                        let (a, b) = range.unwrap_or((0, bytes.len() - 1));
                        let b = b.min(bytes.len() - 1);
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {a}-{b}/{}\r\nContent-Length: {}\r\n\r\n",
                            bytes.len(),
                            b + 1 - a
                        );
                        // One write per response: a separate head and body
                        // write stalls ~40 ms on Nagle + delayed ACK.
                        let mut response = head.into_bytes();
                        response.extend_from_slice(&bytes[a..=b]);
                        if stream.write_all(&response).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        url
    }

    fn build(path: &std::path::Path) {
        let mut w = MdfWriter::new(path.to_str().unwrap()).unwrap();
        w.init_mdf_file().unwrap();
        let g = w.add_channel_group(Some("G")).unwrap();
        w.add_time_channel(&g, "t").unwrap();
        let a = w.add_float_channel(&g, "A").unwrap();
        w.add_float_channel(&g, "B").unwrap();
        w.add_linear_conversion(&a, 1.0, 2.0).unwrap();
        let n = 300_000;
        let t: Vec<f64> = (0..n).map(|i| i as f64 * 1e-3).collect();
        let x: Vec<f64> = (0..n).map(|i| (i % 977) as f64).collect();
        w.start_data_block(&g).unwrap();
        w.write_columns(&g, &[ColumnData::F64(&t), ColumnData::F64(&x), ColumnData::F64(&x)])
            .unwrap();
        w.finish_data_block(&g).unwrap();
        w.finalize().unwrap();
    }

    /// Whole channels and windows over a URL give the same signals batched
    /// and streamed (the path taken above the memory limit), on a row-oriented file split
    /// into several data blocks and on its column-oriented conversion.
    #[test]
    fn streamed_and_batched_whole_reads_agree() {
        let dir = tempfile::tempdir().unwrap();
        let (row, col) = (dir.path().join("row.mf4"), dir.path().join("col.mf4"));
        build(&row);
        let opts = crate::ColumnOptions {
            block_size: 256 * 1024,
            ..Default::default()
        };
        crate::to_column_oriented(&row, &col, &opts).unwrap();
        for path in [&row, &col] {
            let mdf = Mdf::from_file(path.to_str().unwrap()).unwrap();
            let index = MdfIndex::from_file(path.to_str().unwrap()).unwrap();
            assert!(
                index.channel_groups.iter().any(|g| g.data_blocks.len() > 1),
                "several data blocks"
            );
            let url = serve(std::fs::read(path).unwrap());
            let names = ["A", "t", "B", "A"];
            let targets = index.locate_all(&names, &crate::GroupRef::Any).unwrap();
            let option_sets = [
                ReadOptions::new(),
                ReadOptions::new().raw(true),
                ReadOptions::new().time(Some(12.5), Some(250.0)),
                ReadOptions::new().time(Some(100.0), None).raw(true),
                ReadOptions::new().records(1000, 150_000),
            ];
            for options in &option_sets {
                let want = mdf.read_many(&names, options).unwrap();
                let window = options.window().unwrap();
                for limit in [0, u64::MAX] {
                    let got = index
                        .read_many_url_limited(&url, &targets, window, options.raw, limit)
                        .unwrap();
                    for (g, w) in got.iter().zip(&want) {
                        assert_eq!(
                            (&g.values, &g.timestamps),
                            (&w.values, &w.timestamps),
                            "limit {limit} {options:?}"
                        );
                    }
                    // Windowed `values` takes the same two paths.
                    if window != Window::All {
                        for (&(g, c), name) in targets.iter().zip(names) {
                            let got = index.values_window_url(&url, g, c, window, options.raw, limit).unwrap();
                            let want = mdf.values(name, options).unwrap();
                            assert_eq!(
                                format!("{got:?}"),
                                format!("{want:?}"),
                                "values limit {limit} {options:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// A probing reader records every missing data section in one pass.
    #[test]
    fn probing_whole_reads_record_every_section() {
        let blocks: Vec<DataBlockInfo> = [0u64, 10_000, 20_000]
            .iter()
            .map(|&o| DataBlockInfo::plain(o, 24 + 800))
            .collect();
        let store = FragmentStore::new();
        let mut reader = RecordingRangeReader {
            store: &store,
            misses: Vec::new(),
            whole_request: true,
        };
        let result = MdfIndex::for_each_data_section(
            &mut reader,
            &blocks,
            crate::index::sections::BlockCheck::ANY,
            |_| Ok(()),
        );
        assert!(result.is_err());
        assert_eq!(reader.misses, vec![(0, 824), (10_000, 824), (20_000, 824)]);
    }
}
