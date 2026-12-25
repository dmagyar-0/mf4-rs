//! Convert any MDF 4 file into a **column-oriented** MDF 4.20 file that is
//! optimised for reading a single signal from cloud storage.
//!
//! # Output layout
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────┐
//! │ ##ID  ##HD                                                   │  metadata:
//! │ ##FH / ##MD history, then per output group:                  │  one contiguous
//! │   ##DG ##CG ##CN (+ ##TX/##MD/##CC/##SI they reference)      │  region at the
//! │   ##DL (or ##LD) listing the signal's data blocks            │  front
//! ├──────────────────────────────────────────────────────────────┤
//! │ time 0:     ##DV ##DV ##DV …   (contiguous)                  │
//! │ signal A:   ##DV ##DV …        (contiguous)                  │  data: every
//! │ signal B:   ##DV …  ##DI …     (##LD: invalidation bytes)    │  signal's blocks
//! │ signal C:   ##DV …  ##SD       (VLSD stream right after)     │  back to back
//! │ time 1 …                                                     │
//! ├──────────────────────────────────────────────────────────────┤
//! │ ##AT attachments (if any)                                    │
//! └──────────────────────────────────────────────────────────────┘
//! ```
//!
//! * Every signal lives in its **own data group / channel group** holding just
//!   that one channel ("column storage"). Its samples are written as a run of
//!   data blocks of about [`ColumnOptions::block_size`] bytes, placed directly
//!   after each other and listed by an equal-length `##DL` block, so one HTTP
//!   range request fetches the whole signal.
//! * Timestamps are **shared** using the MDF 4.2 *remote master* feature: the
//!   master (time) channel of each source group is written once into its own
//!   group, and every signal group points at it via `cg_cg_master` (channel
//!   group flag bit 3). With [`ColumnOptions::share_identical_time`] source
//!   groups whose time axes are byte-identical share one time group.
//! * Invalidation bits are kept only for channels with at least one invalid
//!   sample (found in a pre-pass over the data). Such a column stores its
//!   values in `##DV` blocks and one invalidation byte per record in matching
//!   `##DI` blocks, listed together by an MDF 4.2 `##LD` block (equal sample
//!   count, "invalidation present" flag). Every other column drops its
//!   invalidation bit and is an equal-length `##DL` of `##DV` blocks.
//!
//!   asammdf users: asammdf 8.8.0 and later cannot parse `##LD` blocks, and
//!   older releases only read `##LD` + `##DI` columns whose values are one
//!   byte wide. A file without invalid samples contains no `##LD`.
//! * Every non-data block sits in one region at the front of the file, so a
//!   reader learns the whole structure from a single prefix fetch. Since the
//!   data-block sizes are all derivable from the metadata (equal-length `##DL`
//!   / `##LD` lists plus the exact cycle counts), an index build never has to
//!   touch the data region.
//!
//! # Streaming
//!
//! The output layout is fully computed before any sample is copied (from the
//! metadata, plus a pre-pass over the data groups that may share a time axis
//! or carry invalidation bits). The source data is then streamed **once** (in
//! [`ColumnOptions::read_chunk_size`] pieces) and each channel's bytes are
//! appended to a small per-channel buffer that is flushed straight to its
//! pre-computed position in the output. Memory stays bounded by
//! [`ColumnOptions::memory_budget`] regardless of file size; nothing is
//! decoded, so the conversion is lossless (raw bytes, conversions, units,
//! comments and sources are carried over).
//!
//! # Supported input
//!
//! Sorted and unsorted data groups, `##DT`/`##DV`/`##DL`/`##HL` data chains,
//! MDF 4.2 `##LD` lists (`##DV` blocks with or without `##DI` blocks),
//! invalidation bits, VLSD (`##SD`) channels, sources, conversions (any
//! chain), file history and attachments, and compressed `##DZ` blocks (inflated
//! while streaming; the output is always uncompressed). Channels that cannot be represented as a
//! single column — array (`##CA`) compositions and VLSD channels stored in a
//! VLSD channel group — are skipped and listed in
//! [`ColumnReport::skipped_channels`], as are structure (`##CN` composition)
//! and synchronization channels.
//!
//! Not carried over: events (`##EV`), the channel hierarchy (`##CH`),
//! channel attachment references and bus-event group flags. A group whose
//! remote master has a different record count is written without a time
//! axis (noted in [`ColumnReport::skipped_channels`]).

use crate::blocks::limits::{CopyBudget, MAX_COPY_DEPTH};
use crate::parsing::record_stream::MAX_UNBACKED_RECORDS;
use std::collections::{HashMap, HashSet};
use std::hash::Hasher;

use crate::blocks::common::{BlockHeader, BlockParse, check_stored_lengths, read_string_block_via_reader};
use crate::blocks::data_list_block::DataListBlock;
use crate::blocks::dz_block::{DZ_HEADER_LEN, DzBlock, DzInfo};
use crate::blocks::file_history_block::{FileHistoryBlock, file_history_comment, now_ns};
use crate::blocks::identification_block::IdentificationBlock;
use crate::blocks::list_data_block::ListDataBlock;
use crate::blocks::metadata_block::MetadataBlock;
use crate::error::MdfError;
use crate::io::{BorrowedSliceReader, ByteRangeReader};

/// Default payload size of one data block (4 MiB).
pub const DEFAULT_BLOCK_SIZE: u64 = 4 * 1024 * 1024;
/// Default cap on the memory used by the per-channel write buffers (64 MiB).
pub const DEFAULT_MEMORY_BUDGET: u64 = 64 * 1024 * 1024;
/// Default size of each sequential read from the source (4 MiB).
pub const DEFAULT_READ_CHUNK: u64 = 4 * 1024 * 1024;

/// Channel-group flag: the group stores VLSD data for another group's channel.
const CG_FLAG_VLSD: u16 = 1;
/// Channel-group flags: bus event / plain bus event group (a property of the
/// source group's channel set, which a single-column group no longer has).
const CG_FLAG_BUS_EVENTS: u16 = (1 << 1) | (1 << 2);
pub use crate::blocks::channel_group_block::CG_FLAG_REMOTE_MASTER;
const CN_FLAG_ALL_INVALID: u32 = 1;
const CN_FLAG_INVAL_BIT_VALID: u32 = 1 << 1;
const CN_FLAG_DEFAULT_X: u32 = 1 << 12;
/// Upper bound for a single metadata block (sanity check against corrupt links).
const MAX_METADATA_BLOCK: u64 = 256 * 1024 * 1024;
/// Smallest per-channel write buffer, whatever the memory budget.
const MIN_STREAM_BUFFER: usize = 4096;
/// Header of every MDF block.
const HDR: u64 = 24;

/// Tuning for [`to_column_oriented`] / [`to_column_oriented_with`].
#[derive(Debug, Clone)]
pub struct ColumnOptions {
    /// Target payload size of one data block, in bytes. Each block holds a
    /// whole number of records; a signal larger than this is split into
    /// several equally sized blocks written back to back and listed by a
    /// `##DL` block. Default [`DEFAULT_BLOCK_SIZE`] (4 MiB).
    pub block_size: u64,
    /// Upper bound for the per-channel write buffers in bytes (each channel
    /// gets `memory_budget / channels_in_group`, at least 4 KiB and at most
    /// one block). Default [`DEFAULT_MEMORY_BUDGET`] (64 MiB).
    ///
    /// Because of the 4 KiB floor, a data group with more than
    /// `memory_budget / 4096` channels uses more than `memory_budget`
    /// (4 KiB per channel).
    pub memory_budget: u64,
    /// Size of each sequential read from the source. Default 4 MiB.
    pub read_chunk_size: u64,
    /// Merge time channels of different source groups when they hold exactly
    /// the same raw timestamps (same layout, conversion and bytes), so all
    /// their signals reference a single time group. Costs one extra read of
    /// the candidate groups' data. Default `true`.
    pub share_identical_time: bool,
}

impl Default for ColumnOptions {
    fn default() -> Self {
        Self {
            block_size: DEFAULT_BLOCK_SIZE,
            memory_budget: DEFAULT_MEMORY_BUDGET,
            read_chunk_size: DEFAULT_READ_CHUNK,
            share_identical_time: true,
        }
    }
}

/// Summary of a column-oriented conversion.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub struct ColumnReport {
    /// Channel groups found in the source (excluding VLSD storage groups).
    pub source_groups: usize,
    /// Time (master) groups written.
    pub time_groups: usize,
    /// Signal groups written (one per signal).
    pub signal_groups: usize,
    /// Source groups whose time axis was identical to an earlier group's and
    /// therefore shares that group's time channel.
    pub shared_time_groups: usize,
    /// Data blocks written (`##DV`/`##DI`/`##SD`).
    pub data_blocks: usize,
    /// Byte offset where the data region starts: everything before it is
    /// metadata, so a reader fetching this prefix sees the whole structure.
    pub metadata_size: u64,
    /// Total size of the output file in bytes.
    pub file_size: u64,
    /// Channels that could not be represented as a column, as
    /// `"group/channel: reason"` (or `"group: reason"` for a group whose
    /// remote master had to be dropped).
    pub skipped_channels: Vec<String>,
}

/// Destination of a column-oriented conversion.
///
/// The output layout is computed up front, so data is written at known
/// absolute offsets rather than strictly sequentially.
pub trait ColumnSink {
    /// Write `bytes` at absolute file position `offset`. Positions never
    /// written before must read back as zero (true for a fresh file or a
    /// zero-filled buffer).
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), MdfError>;

    /// Called once, before any write, with the final output size.
    fn set_size(&mut self, _size: u64) -> Result<(), MdfError> {
        Ok(())
    }
}

impl ColumnSink for Vec<u8> {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), MdfError> {
        let start = usize::try_from(offset)
            .map_err(|_| MdfError::InvalidArgument("output offset exceeds the address space".into()))?;
        let end = start + bytes.len();
        if self.len() < end {
            self.resize(end, 0);
        }
        self[start..end].copy_from_slice(bytes);
        Ok(())
    }

    fn set_size(&mut self, size: u64) -> Result<(), MdfError> {
        let size =
            usize::try_from(size).map_err(|_| MdfError::InvalidArgument("output exceeds the address space".into()))?;
        self.clear();
        self.resize(size, 0);
        Ok(())
    }
}

/// [`ColumnSink`] over anything that is `Write + Seek` (e.g. a `File`).
///
/// Seeks only when the next write is not at the current position.
pub struct SeekSink<W: std::io::Write + std::io::Seek> {
    inner: W,
    pos: Option<u64>,
}

impl<W: std::io::Write + std::io::Seek> std::fmt::Debug for SeekSink<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeekSink")
            .field("pos", &self.pos)
            .finish_non_exhaustive()
    }
}

impl<W: std::io::Write + std::io::Seek> SeekSink<W> {
    /// A sink writing to `inner`, from its start.
    pub fn new(inner: W) -> Self {
        Self { inner, pos: None }
    }

    /// Flush and return the wrapped writer.
    pub fn into_inner(mut self) -> Result<W, MdfError> {
        self.inner.flush()?;
        Ok(self.inner)
    }
}

impl<W: std::io::Write + std::io::Seek> ColumnSink for SeekSink<W> {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), MdfError> {
        if self.pos != Some(offset) {
            self.inner.seek(std::io::SeekFrom::Start(offset))?;
        }
        self.inner.write_all(bytes)?;
        self.pos = Some(offset + bytes.len() as u64);
        Ok(())
    }

    /// Extends the output to `size` up front (by writing its last byte), so
    /// trailing alignment padding that no block covers is still present.
    fn set_size(&mut self, size: u64) -> Result<(), MdfError> {
        if size > 0 {
            self.write_at(size - 1, &[0])?;
        }
        Ok(())
    }
}

/// Convert the MDF file at `input` into a column-oriented MDF 4.20 file at
/// `output` (see the [module docs](self) for the layout).
///
/// The source is streamed once with positional reads (after a pre-pass over
/// the data groups that may share a time axis or carry invalidation bits);
/// memory use is bounded by
/// [`ColumnOptions::memory_budget`]. The output is written to a temporary file
/// in its directory and renamed when it is complete, so `output` may be the
/// input itself, and a failed conversion leaves an existing output file as it
/// was. Not available on `wasm32`; use
/// [`to_column_oriented_with`] there.
#[cfg(not(target_arch = "wasm32"))]
pub fn to_column_oriented(
    input: impl AsRef<std::path::Path>,
    output: impl AsRef<std::path::Path>,
    options: &ColumnOptions,
) -> Result<ColumnReport, MdfError> {
    let path = input
        .as_ref()
        .to_str()
        .ok_or_else(|| MdfError::InvalidArgument("input path is not valid UTF-8".into()))?;
    crate::output_file::replace_file(output.as_ref(), &[input.as_ref()], |file| {
        // Plain positional reads rather than a memory map: the data is copied
        // out in chunks either way, and this keeps the resident set small.
        let mut reader = crate::io::FileRangeReader::new(path)?;
        let mut sink = SeekSink::new(std::io::BufWriter::with_capacity(1 << 20, file));
        let report = to_column_oriented_with(&mut reader, &mut sink, options)?;
        sink.into_inner()?;
        Ok(report)
    })
}

/// Convert an in-memory MDF file into an in-memory column-oriented file.
pub fn to_column_oriented_bytes(input: &[u8], options: &ColumnOptions) -> Result<(Vec<u8>, ColumnReport), MdfError> {
    let mut reader = BorrowedSliceReader { data: input };
    let mut out = Vec::new();
    let report = to_column_oriented_with(&mut reader, &mut out, options)?;
    Ok((out, report))
}

/// Core conversion over any [`ByteRangeReader`] source and [`ColumnSink`]
/// destination.
///
/// Metadata is read first; then the sample data of each data group is
/// streamed sequentially (plus one extra pass over the data groups whose
/// time axes are candidates for sharing or whose channels carry invalidation
/// bits — to keep those bits only where a sample is invalid — and a counting
/// pass over unsorted data groups).
pub fn to_column_oriented_with<R, S>(
    reader: &mut R,
    sink: &mut S,
    options: &ColumnOptions,
) -> Result<ColumnReport, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
    S: ColumnSink + ?Sized,
{
    if options.block_size == 0 {
        return Err(MdfError::InvalidArgument("block_size must be greater than zero".into()));
    }
    let chunk = options.read_chunk_size.clamp(64 * 1024, 1 << 30) as usize;

    let mut src = walk_source(reader)?;
    for dg in 0..src.dgs.len() {
        count_records(reader, &mut src, dg, chunk)?;
    }
    count_unstored_records(&mut src);
    let mut report = ColumnReport {
        source_groups: src.groups.iter().filter(|g| !g.is_vlsd_storage()).count(),
        ..Default::default()
    };
    let plan = plan_output(reader, &src, options, chunk, &mut report)?;
    let layout = build_layout(reader, &src, plan, options)?;

    sink.set_size(layout.file_size)?;
    for (addr, bytes) in &layout.fixed_writes {
        sink.write_at(*addr, bytes)?;
    }
    stream_data(reader, &src, &layout, options, chunk, sink)?;
    for c in &layout.copies {
        copy_range(reader, sink, c.from, c.to, c.len, chunk)?;
    }

    report.data_blocks = layout
        .groups
        .iter()
        .map(|g| {
            (g.values.n_blocks + g.inval.as_ref().map_or(0, |i| i.n_blocks)) as usize + usize::from(g.sd_len.is_some())
        })
        .sum();
    report.metadata_size = layout.metadata_end;
    report.file_size = layout.file_size;
    Ok(report)
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn err(msg: impl Into<String>) -> MdfError {
    MdfError::InvalidFile(msg.into())
}

fn align8(v: u64) -> u64 {
    (v + 7) & !7
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// A raw block split into its parts.
struct RawBlock {
    id: [u8; 4],
    links: Vec<u64>,
    data: Vec<u8>,
}

fn read_header<R>(reader: &mut R, addr: u64) -> Result<BlockHeader, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    BlockHeader::from_bytes(&reader.read_range(addr, HDR)?)
}

fn read_block<R>(reader: &mut R, addr: u64) -> Result<RawBlock, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let header = read_header(reader, addr)?;
    let links_len = header
        .links_nr
        .checked_mul(8)
        .and_then(|l| l.checked_add(HDR))
        .filter(|&l| l <= header.block_len)
        .ok_or_else(|| err(format!("block at {addr:#x} has an inconsistent link count")))?;
    if header.block_len > MAX_METADATA_BLOCK {
        return Err(err(format!(
            "block {} at {addr:#x} is implausibly large ({} bytes)",
            header.id, header.block_len
        )));
    }
    let bytes = reader.read_range(addr, header.block_len)?;
    let mut id = [0u8; 4];
    id.copy_from_slice(&bytes[0..4]);
    let links = (0..header.links_nr as usize)
        .map(|i| u64_at(&bytes, 24 + i * 8))
        .collect();
    Ok(RawBlock {
        id,
        links,
        data: bytes[links_len as usize..].to_vec(),
    })
}

fn assemble(id: &[u8; 4], links: &[u64], data: &[u8]) -> Vec<u8> {
    let len = HDR as usize + links.len() * 8 + data.len();
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(id);
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(len as u64).to_le_bytes());
    out.extend_from_slice(&(links.len() as u64).to_le_bytes());
    for l in links {
        out.extend_from_slice(&l.to_le_bytes());
    }
    out.extend_from_slice(data);
    out
}

fn block_header_bytes(id: &[u8; 4], block_len: u64, links_nr: u64) -> [u8; 24] {
    let mut h = [0u8; 24];
    h[0..4].copy_from_slice(id);
    h[8..16].copy_from_slice(&block_len.to_le_bytes());
    h[16..24].copy_from_slice(&links_nr.to_le_bytes());
    h
}

// ---------------------------------------------------------------------------
// Source model
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    /// `##DT`: records with record id and invalidation bytes.
    Dt,
    /// `##DV`: records with data bytes only.
    Dv,
}

#[derive(Clone)]
struct SrcBlock {
    data_offset: u64,
    /// Length of the data section (for a `##DZ` block: once inflated).
    len: u64,
    kind: BlockKind,
    /// A compressed block: `(block address, block length)` of its `##DZ`.
    zip: Option<(u64, u64)>,
}

impl SrcBlock {
    /// The block's position in the file: `(start, length)`.
    fn stored(&self) -> (u64, u64) {
        self.zip.unwrap_or((self.data_offset - HDR, self.len + HDR))
    }

    /// The data block at `addr` with header `header`: uncompressed, or a
    /// `##DZ` block (whose fixed fields are read) replacing a block that
    /// `leaf` accepts.
    fn at<R>(
        reader: &mut R,
        addr: u64,
        header: &BlockHeader,
        leaf: &impl Fn(&[u8]) -> Option<BlockKind>,
    ) -> Result<Option<Self>, MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        if header.id == "##DZ" {
            let info = DzInfo::from_bytes(&reader.read_range(addr, DZ_HEADER_LEN)?)?;
            let org = info.org_block_id();
            return Ok(leaf(org.as_bytes()).map(|kind| SrcBlock {
                data_offset: addr.saturating_add(DZ_HEADER_LEN),
                len: info.org_data_length,
                kind,
                zip: Some((addr, header.block_len)),
            }));
        }
        Ok(leaf(header.id.as_bytes()).map(|kind| SrcBlock {
            data_offset: addr.saturating_add(HDR),
            len: header.block_len.saturating_sub(HDR),
            kind,
            zip: None,
        }))
    }
}

/// The last `##DZ` block inflated by [`read_src`], kept while a stream is
/// read from it in chunks.
#[derive(Default)]
struct Inflated {
    addr: u64,
    data: Vec<u8>,
}

/// Bytes `[off, off + n)` of `blk`'s data section (inflating a compressed
/// block once, into `cache`).
fn read_src<R>(reader: &mut R, blk: &SrcBlock, off: u64, n: u64, cache: &mut Inflated) -> Result<Vec<u8>, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let Some((addr, block_len)) = blk.zip else {
        return reader.read_range(blk.data_offset + off, n);
    };
    if cache.addr != addr || cache.data.len() as u64 != blk.len {
        let raw = reader.read_range(addr, block_len)?;
        let data = DzBlock::from_bytes(&raw)?.decompress()?;
        if data.len() as u64 != blk.len {
            return Err(err(format!(
                "compressed block at {addr:#x} inflates to an unexpected size"
            )));
        }
        *cache = Inflated { addr, data };
    }
    let (from, to) = (off as usize, (off + n) as usize);
    cache
        .data
        .get(from..to)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| err(format!("read past the inflated data of the block at {addr:#x}")))
}

struct SrcChannel {
    name: Option<String>,
    links: Vec<u64>,
    /// Data section (after the links): 72 bytes for MDF 4.
    data: Vec<u8>,
    channel_type: u8,
    bit_offset: u8,
    byte_offset: u32,
    bit_count: u32,
    flags: u32,
    inval_pos: u32,
}

impl SrcChannel {
    fn is_master(&self) -> bool {
        self.channel_type == 2 || self.channel_type == 3
    }

    fn is_virtual(&self) -> bool {
        self.channel_type == 3 || self.channel_type == 6
    }

    /// Bytes this channel occupies in a record (in `u64`, so corrupt bit
    /// counts cannot overflow).
    fn byte_len(&self) -> u64 {
        if self.is_virtual() {
            0
        } else {
            (self.bit_offset as u64 + self.bit_count as u64).div_ceil(8)
        }
    }

    /// Bytes its column stores per record (see [`OutGroup::data_bytes`]), for
    /// a channel that [`fits`](Self::fits) in a record.
    fn stored_len(&self) -> u32 {
        if self.is_virtual() {
            0
        } else {
            (self.byte_len() as u32).max(1)
        }
    }

    /// Whether the channel's bytes lie inside a record of `samples` data bytes.
    fn fits(&self, samples: u32) -> bool {
        self.bit_offset <= 7 && self.byte_offset as u64 + self.byte_len() <= samples as u64
    }
}

struct SrcGroup {
    dg: usize,
    cg_addr: u64,
    links: Vec<u64>,
    record_id: u64,
    flags: u16,
    path_separator: u16,
    samples: u32,
    inval_bytes: u32,
    name: Option<String>,
    channels: Vec<SrcChannel>,
    /// `cg_cycle_count`: what the group says it has.
    cycles: u64,
    /// Records actually present in the data (filled by `count_records`, and
    /// by `count_unstored_records` for a group whose records have no bytes).
    records: u64,
    /// Whether stored data confirms `records`.
    backed: bool,
}

impl SrcGroup {
    fn is_vlsd_storage(&self) -> bool {
        self.flags & CG_FLAG_VLSD != 0
    }

    fn remote_master_link(&self) -> u64 {
        if self.flags & CG_FLAG_REMOTE_MASTER != 0 {
            self.links.get(6).copied().unwrap_or(0)
        } else {
            0
        }
    }

    fn label(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("group@{:#x}", self.cg_addr))
    }
}

struct SrcDg {
    rec_id_len: u8,
    comment: u64,
    blocks: Vec<SrcBlock>,
    /// MDF 4.2 `##LD` storage: `blocks` are `##DV` blocks (data bytes only)
    /// and the invalidation bytes, if stored, are in `inval_blocks`.
    list_data: bool,
    inval_blocks: Vec<SrcBlock>,
    groups: Vec<usize>,
}

struct Source {
    hd: RawBlock,
    dgs: Vec<SrcDg>,
    groups: Vec<SrcGroup>,
}

fn walk_source<R>(reader: &mut R) -> Result<Source, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    IdentificationBlock::from_bytes(&reader.read_range(0, 64)?)?;
    let hd = read_block(reader, 64)?;
    if &hd.id != b"##HD" || hd.links.len() < 6 {
        return Err(MdfError::BlockIDError {
            actual: String::from_utf8_lossy(&hd.id).into_owned(),
            expected: "##HD".into(),
        });
    }

    let mut dgs = Vec::new();
    let mut groups = Vec::new();
    let mut visited = HashSet::new();
    // Groups that share data blocks each get a copy: limit what a small file
    // can grow to.
    let (mut end, mut copied) = (0u64, 0u64);
    // Lists that several groups share are followed once.
    let mut storages: HashMap<u64, Storage> = HashMap::new();
    let mut dg_addr = hd.links[0];
    while dg_addr != 0 {
        if !visited.insert(dg_addr) {
            return Err(MdfError::BlockLinkError(format!("cycle in ##DG chain at {dg_addr:#x}")));
        }
        let dg = read_block(reader, dg_addr)?;
        if &dg.id != b"##DG" || dg.links.len() < 4 || dg.data.is_empty() {
            return Err(err(format!("expected a ##DG block at {dg_addr:#x}")));
        }
        let dg_index = dgs.len();
        let storage = match storages.get(&dg.links[2]) {
            Some(storage) => storage.clone(),
            None => {
                let storage = collect_data_blocks(reader, dg.links[2])?;
                storages.insert(dg.links[2], storage.clone());
                storage
            }
        };
        for (at, len) in storage.blocks.iter().chain(&storage.inval_blocks).map(SrcBlock::stored) {
            end = end.max(at.saturating_add(len));
            copied = copied.saturating_add(len);
        }
        if !CopyBudget::new(end).take(copied) {
            return Err(MdfError::Unsupported(
                "the channel groups share more data blocks than can be copied for each".into(),
            ));
        }
        let mut src_dg = SrcDg {
            rec_id_len: dg.data[0],
            comment: dg.links[3],
            blocks: storage.blocks,
            list_data: storage.list_data,
            inval_blocks: storage.inval_blocks,
            groups: Vec::new(),
        };
        if !matches!(src_dg.rec_id_len, 0 | 1 | 2 | 4 | 8) {
            return Err(err(format!(
                "invalid record id size {} at {dg_addr:#x}",
                src_dg.rec_id_len
            )));
        }

        let mut cg_addr = dg.links[1];
        while cg_addr != 0 {
            if !visited.insert(cg_addr) {
                return Err(MdfError::BlockLinkError(format!("cycle in ##CG chain at {cg_addr:#x}")));
            }
            let cg = read_block(reader, cg_addr)?;
            if &cg.id != b"##CG" || cg.links.len() < 6 || cg.data.len() < 32 {
                return Err(err(format!("expected a ##CG block at {cg_addr:#x}")));
            }
            let name = read_string_block_via_reader(reader, cg.links[2])?;
            let next_cg = cg.links[0];
            let mut channels = Vec::new();
            let mut cn_addr = cg.links[1];
            while cn_addr != 0 {
                if !visited.insert(cn_addr) {
                    return Err(MdfError::BlockLinkError(format!("cycle in ##CN chain at {cn_addr:#x}")));
                }
                let cn = read_block(reader, cn_addr)?;
                if &cn.id != b"##CN" || cn.links.len() < 8 || cn.data.len() < 72 {
                    return Err(err(format!("expected a ##CN block at {cn_addr:#x}")));
                }
                let d = &cn.data;
                channels.push(SrcChannel {
                    name: read_string_block_via_reader(reader, cn.links[2])?,
                    channel_type: d[0],
                    bit_offset: d[3],
                    byte_offset: u32_at(d, 4),
                    bit_count: u32_at(d, 8),
                    flags: u32_at(d, 12),
                    inval_pos: u32_at(d, 16),
                    links: cn.links.clone(),
                    data: cn.data.clone(),
                });
                cn_addr = cn.links[0];
            }
            // An ##LD list without ##DI blocks stores no invalidation bytes:
            // every value is valid.
            let stored_inval = if src_dg.list_data && src_dg.inval_blocks.is_empty() {
                0
            } else {
                u32_at(&cg.data, 28)
            };
            src_dg.groups.push(groups.len());
            groups.push(SrcGroup {
                dg: dg_index,
                cg_addr,
                record_id: u64_at(&cg.data, 0),
                flags: u16_at(&cg.data, 16),
                path_separator: u16_at(&cg.data, 18),
                samples: u32_at(&cg.data, 24),
                inval_bytes: stored_inval,
                links: cg.links,
                name,
                channels,
                cycles: u64_at(&cg.data, 8),
                records: 0,
                backed: true,
            });
            cg_addr = next_cg;
        }
        if src_dg.list_data && src_dg.rec_id_len != 0 {
            return Err(MdfError::Unsupported(format!(
                "##LD data at {dg_addr:#x} in a data group with record ids is not supported"
            )));
        }
        if src_dg.list_data && src_dg.groups.len() != 1 {
            return Err(err(format!(
                "##LD data at {dg_addr:#x} must belong to exactly one channel group"
            )));
        }
        if src_dg.list_data && !src_dg.inval_blocks.is_empty() {
            // ##DI block i holds the invalidation bytes of ##DV block i.
            let g = &groups[src_dg.groups[0]];
            let (data, inval) = (g.samples as u64, g.inval_bytes as u64);
            let paired = data > 0
                && inval > 0
                && src_dg.blocks.len() == src_dg.inval_blocks.len()
                && src_dg
                    .blocks
                    .iter()
                    .zip(&src_dg.inval_blocks)
                    .all(|(v, i)| v.len % data == 0 && i.len % inval == 0 && v.len / data == i.len / inval);
            if !paired {
                return Err(err(format!(
                    "##LD at {dg_addr:#x}: ##DV and ##DI blocks do not hold the same records"
                )));
            }
        }
        dgs.push(src_dg);
        dg_addr = dg.links[0];
    }
    Ok(Source { hd, dgs, groups })
}

/// A data group's data blocks.
#[derive(Clone, Default)]
struct Storage {
    blocks: Vec<SrcBlock>,
    list_data: bool,
    inval_blocks: Vec<SrcBlock>,
}

/// Follow a data group's `##DT`/`##DV`/`##DL`/`##HL` chain, or its MDF 4.2
/// `##LD` chain (`##DV` blocks plus optional `##DI` blocks).
fn collect_data_blocks<R>(reader: &mut R, addr: u64) -> Result<Storage, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let mut out = Storage::default();
    if addr != 0 && read_header(reader, addr)?.id == "##LD" {
        out.list_data = true;
        let mut next = addr;
        let mut visited = HashSet::new();
        while next != 0 {
            if !visited.insert(next) {
                return Err(MdfError::BlockLinkError(format!("cycle in ##LD chain at {next:#x}")));
            }
            let block = read_block(reader, next)?;
            if &block.id != b"##LD" {
                return Err(unsupported_block(&String::from_utf8_lossy(&block.id), next));
            }
            let list = ListDataBlock::from_bytes(&assemble(&block.id, &block.links, &block.data))?;
            if list.has_invalidation() != !out.inval_blocks.is_empty() && !out.blocks.is_empty() {
                return Err(err("##LD chain mixes lists with and without ##DI blocks"));
            }
            for (links, id, target) in [
                (&list.data_links, "##DV", &mut out.blocks),
                (&list.invalidation_links, "##DI", &mut out.inval_blocks),
            ] {
                for &l in links {
                    if l == 0 {
                        return Err(MdfError::Unsupported(
                            "##LD with a NIL data or ##DI link is not supported".into(),
                        ));
                    }
                    let h = read_header(reader, l)?;
                    let leaf = |found: &[u8]| (found == id.as_bytes()).then_some(BlockKind::Dv);
                    match SrcBlock::at(reader, l, &h, &leaf)? {
                        Some(block) => target.push(block),
                        None => return Err(unsupported_block(&h.id, l)),
                    }
                }
            }
            next = list.next;
        }
        check_blocks(reader, &out.blocks)?;
        check_blocks(reader, &out.inval_blocks)?;
        return Ok(out);
    }
    collect_chain(reader, addr, &mut out.blocks, |id| match id {
        b"##DT" => Some(BlockKind::Dt),
        b"##DV" => Some(BlockKind::Dv),
        _ => None,
    })?;
    check_blocks(reader, &out.blocks)?;
    Ok(out)
}

/// Follow a VLSD channel's `##SD`/`##DL`/`##HL` chain.
fn collect_sd_blocks<R>(reader: &mut R, addr: u64) -> Result<Vec<SrcBlock>, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let mut out = Vec::new();
    collect_chain(reader, addr, &mut out, |id| (id == b"##SD").then_some(BlockKind::Dt))?;
    check_blocks(reader, &out)?;
    Ok(out)
}

fn collect_chain<R>(
    reader: &mut R,
    mut addr: u64,
    out: &mut Vec<SrcBlock>,
    leaf: impl Fn(&[u8]) -> Option<BlockKind>,
) -> Result<(), MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let mut visited = HashSet::new();
    while addr != 0 {
        if !visited.insert(addr) {
            return Err(MdfError::BlockLinkError(format!("cycle in data chain at {addr:#x}")));
        }
        let header = read_header(reader, addr)?;
        let id = header.id.as_bytes();
        if let Some(block) = SrcBlock::at(reader, addr, &header, &leaf)? {
            out.push(block);
            return Ok(());
        }
        match id {
            b"##DL" => {
                let dl = read_block(reader, addr)?;
                for &frag in dl.links.iter().skip(1) {
                    if frag == 0 {
                        continue;
                    }
                    let fh = read_header(reader, frag)?;
                    match SrcBlock::at(reader, frag, &fh, &leaf)? {
                        Some(block) => out.push(block),
                        None => return Err(unsupported_block(&fh.id, frag)),
                    }
                }
                addr = dl.links.first().copied().unwrap_or(0);
            }
            b"##HL" => {
                let hl = read_block(reader, addr)?;
                addr = hl.links.first().copied().unwrap_or(0);
            }
            _ => return Err(unsupported_block(&header.id, addr)),
        }
    }
    Ok(())
}

/// Refuse blocks that lie outside the file or are listed repeatedly: the
/// output is laid out (and, in memory, allocated) from these lengths before
/// any data is read. The file's length is not known here, so the last byte the
/// blocks claim is read instead.
fn check_blocks<R>(reader: &mut R, blocks: &[SrcBlock]) -> Result<(), MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let end = blocks
        .iter()
        .map(|b| b.stored())
        .map(|(at, len)| at.saturating_add(len))
        .max();
    let Some(end) = end.filter(|&e| e > 0) else {
        return Ok(());
    };
    reader.read_range(end - 1, 1)?;
    check_stored_lengths(blocks.iter().map(|b| b.stored().1), end)
}

fn unsupported_block(id: &str, addr: u64) -> MdfError {
    MdfError::BlockIDError {
        actual: format!("{id} at {addr:#x}"),
        expected: "a data block".into(),
    }
}

// ---------------------------------------------------------------------------
// Record streaming
// ---------------------------------------------------------------------------

/// Framing information for the records of one data group.
struct Framing {
    id_len: usize,
    /// `(record id, group position in dg.groups, record bytes after the id, is VLSD storage)`
    by_id: HashMap<u64, (usize, usize, bool)>,
    sorted: bool,
}

impl Framing {
    fn new(src: &Source, dg: usize) -> Result<Self, MdfError> {
        let d = &src.dgs[dg];
        let sorted = d.groups.len() == 1;
        let mut by_id = HashMap::new();
        for (pos, &g) in d.groups.iter().enumerate() {
            let grp = &src.groups[g];
            let size = grp.samples as usize + grp.inval_bytes as usize;
            if !sorted
                && by_id
                    .insert(grp.record_id, (pos, size, grp.is_vlsd_storage()))
                    .is_some()
            {
                return Err(err(format!(
                    "duplicate record id {} in an unsorted data group",
                    grp.record_id
                )));
            }
            if sorted {
                by_id.insert(0, (pos, size, grp.is_vlsd_storage()));
            }
        }
        if !sorted && d.rec_id_len == 0 {
            return Err(err("data group with several channel groups but no record ids"));
        }
        Ok(Self {
            id_len: d.rec_id_len as usize,
            by_id,
            sorted,
        })
    }

    /// Length of the record at the start of `buf` and its group position, or
    /// `None` if `buf` does not hold a complete record yet. `avail` is the
    /// number of bytes left in the data group counting from the start of
    /// `buf`; a record that cannot fit in them is an error (a truncated record
    /// or a corrupt VLSD length), so nothing is ever buffered beyond the data.
    fn next(
        &self,
        buf: &[u8],
        avail: u64,
        kind: BlockKind,
        dv_size: usize,
    ) -> Result<Option<(usize, usize, usize, bool)>, MdfError> {
        let need = |len: usize| -> Result<bool, MdfError> {
            if len as u64 > avail {
                return Err(err(format!(
                    "data ends inside a record ({len}-byte record, {avail} bytes left; truncated data or corrupt record length)"
                )));
            }
            Ok(buf.len() >= len)
        };
        if kind == BlockKind::Dv {
            return Ok(need(dv_size)?.then_some((dv_size, 0, 0, false)));
        }
        if self.sorted {
            let (pos, size, _) = self.by_id[&0];
            let len = self.id_len + size;
            return Ok(need(len)?.then_some((len, pos, self.id_len, false)));
        }
        if !need(self.id_len)? {
            return Ok(None);
        }
        let id = match self.id_len {
            1 => buf[0] as u64,
            2 => u16_at(buf, 0) as u64,
            4 => u32_at(buf, 0) as u64,
            _ => u64_at(buf, 0),
        };
        let &(pos, size, vlsd) = self
            .by_id
            .get(&id)
            .ok_or_else(|| err(format!("unknown record id {id} in unsorted data group")))?;
        if vlsd {
            if !need(self.id_len + 4)? {
                return Ok(None);
            }
            let len = self.id_len + 4 + u32_at(buf, self.id_len) as usize;
            return Ok(need(len)?.then_some((len, pos, self.id_len, true)));
        }
        let len = self.id_len + size;
        Ok(need(len)?.then_some((len, pos, self.id_len, false)))
    }
}

/// Stream every record of data group `dg` once, calling `f(group_position,
/// record_without_id)` for each fixed-length record (VLSD storage records are
/// skipped). Records may straddle data-block boundaries. Returns the record
/// count per group position.
fn stream_records<R, F>(reader: &mut R, src: &Source, dg: usize, chunk: usize, mut f: F) -> Result<Vec<u64>, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
    F: FnMut(usize, &[u8]) -> Result<(), MdfError>,
{
    let d = &src.dgs[dg];
    let mut counts = vec![0u64; d.groups.len()];
    if d.groups.is_empty() {
        return Ok(counts);
    }
    if d.list_data {
        return stream_list_data(reader, src, dg, chunk, f);
    }
    let framing = Framing::new(src, dg)?;
    let first = &src.groups[d.groups[0]];
    let dv_size = first.samples as usize;
    if d.blocks.iter().any(|b| b.kind == BlockKind::Dv) {
        if !framing.sorted || first.inval_bytes != 0 {
            return Err(MdfError::Unsupported(
                "##DV data blocks are only supported for sorted groups without invalidation bytes".into(),
            ));
        }
        if dv_size == 0 {
            return Ok(counts);
        }
    }
    if framing.sorted && framing.id_len + first.samples as usize + first.inval_bytes as usize == 0 {
        return Ok(counts);
    }

    // Sorted data: read whole records per chunk so records only need
    // re-assembly where they straddle a data-block boundary.
    let chunk = if framing.sorted {
        let dt_len = framing.id_len + first.samples as usize + first.inval_bytes as usize;
        let rec = dt_len.max(dv_size).max(1);
        (chunk / rec).max(1) * rec
    } else {
        chunk
    };
    let mut pending: Vec<u8> = Vec::new();
    let mut kind = BlockKind::Dt;
    // Data-group bytes not read yet.
    let mut unread: u64 = d.blocks.iter().fold(0u64, |s, b| s.saturating_add(b.len));
    let mut cache = Inflated::default();
    for blk in &d.blocks {
        if blk.kind != kind && !pending.is_empty() {
            return Err(err("a record straddles a ##DT/##DV block boundary"));
        }
        kind = blk.kind;
        let mut off = 0u64;
        while off < blk.len {
            let n = (blk.len - off).min(chunk as u64);
            let bytes = read_src(reader, blk, off, n, &mut cache)?;
            off += n;
            unread -= n;
            let buf: &[u8] = if pending.is_empty() {
                &bytes
            } else {
                pending.extend_from_slice(&bytes);
                &pending
            };
            let mut pos = 0usize;
            while pos < buf.len() {
                let avail = (buf.len() - pos) as u64 + unread;
                let Some((len, gpos, id_len, vlsd)) = framing.next(&buf[pos..], avail, kind, dv_size)? else {
                    break;
                };
                if !vlsd {
                    f(gpos, &buf[pos + id_len..pos + len])?;
                }
                counts[gpos] += 1;
                pos += len;
            }
            pending = buf[pos..].to_vec();
        }
    }
    Ok(counts)
}

/// [`stream_records`] for `##LD` storage: the records of the data group's
/// only channel group, each joined from its `##DV` data bytes and its `##DI`
/// invalidation bytes (when stored), read in record-aligned chunks.
fn stream_list_data<R, F>(reader: &mut R, src: &Source, dg: usize, chunk: usize, mut f: F) -> Result<Vec<u64>, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
    F: FnMut(usize, &[u8]) -> Result<(), MdfError>,
{
    let d = &src.dgs[dg];
    let g = &src.groups[d.groups[0]];
    let records = list_data_records(d, g);
    let (data_size, inval_size) = (g.samples as u64, g.inval_bytes as u64);
    let per_chunk = (chunk as u64 / (data_size + inval_size).max(1)).max(1);
    let mut record = Vec::with_capacity((data_size + inval_size) as usize);
    let mut first = 0u64;
    let (mut data_cache, mut bits_cache) = (Inflated::default(), Inflated::default());
    while first < records {
        let n = per_chunk.min(records - first);
        let data = read_stream(reader, &d.blocks, first * data_size, n * data_size, &mut data_cache)?;
        let bits = read_stream(
            reader,
            &d.inval_blocks,
            first * inval_size,
            n * inval_size,
            &mut bits_cache,
        )?;
        for r in 0..n as usize {
            record.clear();
            record.extend_from_slice(&data[r * data_size as usize..(r + 1) * data_size as usize]);
            record.extend_from_slice(&bits[r * inval_size as usize..(r + 1) * inval_size as usize]);
            f(0, &record)?;
        }
        first += n;
    }
    Ok(vec![records])
}

/// Records of the only channel group of an `##LD` data group: whole records
/// in the `##DV` stream (and in the `##DI` stream, when stored).
fn list_data_records(d: &SrcDg, g: &SrcGroup) -> u64 {
    let total = |blocks: &[SrcBlock]| blocks.iter().map(|b| b.len).sum::<u64>();
    let data = total(&d.blocks).checked_div(g.samples as u64);
    let inval = total(&d.inval_blocks).checked_div(g.inval_bytes as u64);
    match (data, inval) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => 0,
    }
}

/// Bytes `[from, from + len)` of the stream formed by `blocks`' data sections.
fn read_stream<R>(
    reader: &mut R,
    blocks: &[SrcBlock],
    from: u64,
    len: u64,
    cache: &mut Inflated,
) -> Result<Vec<u8>, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let mut out = Vec::with_capacity(len as usize);
    let to = from + len;
    let mut start = 0u64;
    for b in blocks {
        let end = start + b.len;
        let (lo, hi) = (from.max(start), to.min(end));
        if lo < hi {
            out.extend_from_slice(&read_src(reader, b, lo - start, hi - lo, cache)?);
        }
        if end >= to {
            break;
        }
        start = end;
    }
    if out.len() as u64 != len {
        return Err(err("##LD data ends before its last record"));
    }
    Ok(out)
}

/// Determine the number of records of every group in data group `dg`.
///
/// Sorted groups are counted from the data-block sizes (no data is read);
/// unsorted groups need a pass over the records.
fn count_records<R>(reader: &mut R, src: &mut Source, dg: usize, chunk: usize) -> Result<(), MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let d = &src.dgs[dg];
    if d.list_data {
        let gi = d.groups[0];
        src.groups[gi].records = list_data_records(d, &src.groups[gi]);
        return Ok(());
    }
    if d.groups.len() == 1 {
        let g = &src.groups[d.groups[0]];
        let dt_size = d.rec_id_len as u64 + g.samples as u64 + g.inval_bytes as u64;
        let (mut dt, mut dv) = (0u64, 0u64);
        for b in &d.blocks {
            match b.kind {
                BlockKind::Dt => dt += b.len,
                BlockKind::Dv => dv += b.len,
            }
        }
        let n = dt.checked_div(dt_size).unwrap_or(0) + dv.checked_div(g.samples as u64).unwrap_or(0);
        let gi = d.groups[0];
        src.groups[gi].records = n;
        return Ok(());
    }
    let counts = stream_records(reader, src, dg, chunk, |_, _| Ok(()))?;
    let groups = src.dgs[dg].groups.clone();
    for (pos, g) in groups.into_iter().enumerate() {
        src.groups[g].records = counts[pos];
    }
    Ok(())
}

/// Whether the records of group `g` have any bytes.
fn stores_records(src: &Source, g: &SrcGroup) -> bool {
    src.dgs[g.dg].rec_id_len > 0 || g.samples > 0 || g.inval_bytes > 0
}

/// Set the number of records of the groups that store no bytes per record:
/// their cycle count, by the rule of `RawDataGroup::records`.
fn count_unstored_records(src: &mut Source) {
    // Most records of a group with data, by its remote master.
    let mut users: HashMap<u64, u64> = HashMap::new();
    for u in &src.groups {
        if u.samples > 0 && !src.dgs[u.dg].blocks.is_empty() {
            let most = users.entry(u.remote_master_link()).or_default();
            *most = u.records.max(*most);
        }
    }
    for i in 0..src.groups.len() {
        let g = &src.groups[i];
        if g.is_vlsd_storage() || stores_records(src, g) {
            continue;
        }
        let user = users.get(&g.cg_addr).copied();
        let g = &mut src.groups[i];
        g.records = user.map_or(g.cycles, |records| g.cycles.min(records));
        g.backed = user.is_some();
    }
}

// ---------------------------------------------------------------------------
// Planning
// ---------------------------------------------------------------------------

/// One output data group (= one channel group = one channel).
struct OutGroup {
    src_group: usize,
    channel: usize,
    is_time: bool,
    /// Index (into the output groups) of the time group, for signal groups.
    master: Option<usize>,
    /// Bytes stored for each record: those of the channel, or one zero byte
    /// for a channel without any that is not virtual. Its number of records
    /// is only known from the data.
    data_bytes: u32,
    /// Whether the column keeps an invalidation byte per record (stored in
    /// `##DI` blocks next to the `##DV` values, listed by an `##LD`). Only
    /// channels with at least one invalid sample keep one.
    inval: bool,
    records: u64,
    /// VLSD `##SD` source fragments (empty = fixed-length channel).
    sd_blocks: Vec<SrcBlock>,
    vlsd: bool,
}

/// Decide which output groups to write and which time group each signal uses.
fn plan_output<R>(
    reader: &mut R,
    src: &Source,
    options: &ColumnOptions,
    chunk: usize,
    report: &mut ColumnReport,
) -> Result<Vec<OutGroup>, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    // Local master channel of each source group.
    let master_of: Vec<Option<usize>> = src
        .groups
        .iter()
        .map(|g| {
            if g.is_vlsd_storage() {
                return None;
            }
            g.channels.iter().position(|c| c.is_master() && c.fits(g.samples))
        })
        .collect();

    // Group representing each source group's time axis (identical axes
    // merge), and the channels with at least one invalid sample — found in
    // one pass over the data groups that need either.
    let mut rep: Vec<usize> = (0..src.groups.len()).collect();
    let invalid = prescan(reader, src, &master_of, options.share_identical_time, chunk, &mut rep)?;
    report.shared_time_groups = (0..src.groups.len())
        .filter(|&g| master_of[g].is_some() && rep[g] != g)
        .count();

    let mut out: Vec<OutGroup> = Vec::new();
    let mut time_out: HashMap<usize, usize> = HashMap::new();
    let addr_to_group: HashMap<u64, usize> = src.groups.iter().enumerate().map(|(i, g)| (g.cg_addr, i)).collect();

    for (gi, g) in src.groups.iter().enumerate() {
        if g.is_vlsd_storage() {
            continue;
        }
        // Which source group provides this group's time axis? A remote master
        // is only usable when it has one sample per record of this group.
        let time_src = match master_of[gi] {
            Some(_) => Some(rep[gi]),
            None => {
                let remote = addr_to_group
                    .get(&g.remote_master_link())
                    .copied()
                    .filter(|&m| master_of[m].is_some());
                match remote {
                    Some(m) if src.groups[m].records == g.records => Some(rep[m]),
                    Some(m) => {
                        report.skipped_channels.push(format!(
                            "{}: remote master dropped ({} records, master group has {})",
                            g.label(),
                            g.records,
                            src.groups[m].records
                        ));
                        None
                    }
                    None => None,
                }
            }
        };
        // The time group is written the first time any group needs it.
        let master = time_src.map(|t| {
            *time_out.entry(t).or_insert_with(|| {
                let tg = &src.groups[t];
                let ch = &tg.channels[master_of[t].unwrap()];
                out.push(OutGroup {
                    src_group: t,
                    channel: master_of[t].unwrap(),
                    is_time: true,
                    master: None,
                    data_bytes: ch.stored_len(),
                    // A virtual channel has no ##DV stream to pair a ##DI with.
                    inval: !ch.is_virtual() && invalid.contains(&(t, master_of[t].unwrap())),
                    records: tg.records,
                    sd_blocks: Vec::new(),
                    vlsd: false,
                });
                out.len() - 1
            })
        });

        for (ci, ch) in g.channels.iter().enumerate() {
            if Some(ci) == master_of[gi] {
                continue;
            }
            let label = || format!("{}/{}", g.label(), ch.name.as_deref().unwrap_or("<unnamed>"));
            if !ch.fits(g.samples) {
                report
                    .skipped_channels
                    .push(format!("{}: lies outside the record", label()));
                continue;
            }
            if ch.is_master() {
                report
                    .skipped_channels
                    .push(format!("{}: additional master channel", label()));
                continue;
            }
            if ch.channel_type == 4 {
                // Its cn_data link (attachment/stream reference) is not carried over.
                report
                    .skipped_channels
                    .push(format!("{}: synchronization channels are not supported", label()));
                continue;
            }
            if ch.links[1] != 0 {
                let id = read_header(reader, ch.links[1])?.id;
                if id == "##CA" || id == "##CN" {
                    let kind = if id == "##CA" {
                        "array (##CA)"
                    } else {
                        "structure (##CN composition)"
                    };
                    report
                        .skipped_channels
                        .push(format!("{}: {kind} channels are not supported", label()));
                    continue;
                }
            }
            let mut sd_blocks = Vec::new();
            let mut vlsd = false;
            if ch.channel_type == 1 && ch.links[5] != 0 {
                let target = read_header(reader, ch.links[5])?;
                if target.id == "##CG" {
                    report.skipped_channels.push(format!(
                        "{}: VLSD data stored in a VLSD channel group is not supported",
                        label()
                    ));
                    continue;
                }
                sd_blocks = collect_sd_blocks(reader, ch.links[5])?;
                vlsd = true;
            }
            out.push(OutGroup {
                src_group: gi,
                channel: ci,
                is_time: false,
                master,
                data_bytes: ch.stored_len(),
                inval: !ch.is_virtual() && invalid.contains(&(gi, ci)),
                records: g.records,
                sd_blocks,
                vlsd,
            });
        }
    }
    // Their padding is written although no source data confirms the count.
    let unbacked = out
        .iter()
        .filter(|o| o.data_bytes > 0 && !src.groups[o.src_group].backed)
        .fold(0u64, |n, o| n.saturating_add(o.records));
    if unbacked > MAX_UNBACKED_RECORDS {
        return Err(MdfError::InvalidArgument(format!(
            "refusing to write {unbacked} records without data: the file stores no data that confirms this \
             count, and at most {MAX_UNBACKED_RECORDS} are written without"
        )));
    }
    report.time_groups = out.iter().filter(|o| o.is_time).count();
    report.signal_groups = out.len() - report.time_groups;
    Ok(out)
}

fn has_inval(g: &SrcGroup, ch: &SrcChannel) -> bool {
    ch.flags & CN_FLAG_ALL_INVALID == 0 && ch.flags & CN_FLAG_INVAL_BIT_VALID != 0 && (ch.inval_pos / 8) < g.inval_bytes
}

/// `(byte index in the record after the id, bit mask)` of the channel's
/// invalidation bit, when it uses one.
fn inval_bit(g: &SrcGroup, ch: &SrcChannel) -> Option<(usize, u8)> {
    has_inval(g, ch).then(|| {
        let bit = ch.inval_pos as usize;
        (g.samples as usize + bit / 8, 1u8 << (bit % 8))
    })
}

/// One pass over the data groups that need it:
///
/// * with `share_time`, point `rep[g]` at the first group whose time axis is
///   byte-identical to `g`'s (only groups with the same record count and
///   master layout are compared, so files without shareable axes pay
///   nothing);
/// * return the `(group, channel)` pairs whose invalidation bit is set in at
///   least one record. Only those columns keep invalidation bits (in `##DI`
///   blocks); a channel that is never invalid is written without them.
fn prescan<R>(
    reader: &mut R,
    src: &Source,
    master_of: &[Option<usize>],
    share_time: bool,
    chunk: usize,
    rep: &mut [usize],
) -> Result<HashSet<(usize, usize)>, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    // Time-sharing candidates: groups whose masters could be identical.
    type Key = (u64, u8, u8, u8, u32, u64, u32, u64, [Option<String>; 2], bool, Vec<u8>);
    let mut candidates: Vec<Vec<usize>> = Vec::new();
    if share_time {
        let mut by_key: HashMap<Key, Vec<usize>> = HashMap::new();
        for (g, m) in master_of.iter().enumerate() {
            let Some(m) = *m else { continue };
            let grp = &src.groups[g];
            let ch = &grp.channels[m];
            let key = (
                grp.records,
                ch.channel_type,
                ch.data[2],
                ch.bit_offset,
                ch.bit_count,
                ch.byte_len(),
                ch.flags,
                ch.links[4], // same conversion block
                [
                    // same name and unit
                    read_string_block_via_reader(reader, ch.links[2])?,
                    read_string_block_via_reader(reader, ch.links[6])?,
                ],
                has_inval(grp, ch),
                ch.data[..2].to_vec(),
            );
            by_key.entry(key).or_default().push(g);
        }
        candidates = by_key.into_values().filter(|v| v.len() > 1).collect();
    }
    let wanted: HashSet<usize> = candidates.iter().flatten().copied().collect();

    let mut hashes: HashMap<usize, (u64, u64)> = HashMap::new();
    let mut invalid: HashSet<(usize, usize)> = HashSet::new();
    for (dgi, d) in src.dgs.iter().enumerate() {
        // Masters to hash: (group position, group).
        let targets: Vec<(usize, usize)> = d
            .groups
            .iter()
            .enumerate()
            .filter(|(_, g)| wanted.contains(g))
            .map(|(pos, &g)| (pos, g))
            .collect();
        // Invalidation bits to watch, per group position: (channel, byte, mask).
        let mut watch: Vec<Vec<(usize, usize, u8)>> = d
            .groups
            .iter()
            .map(|&g| {
                let grp = &src.groups[g];
                if grp.is_vlsd_storage() {
                    return Vec::new();
                }
                grp.channels
                    .iter()
                    .enumerate()
                    .filter(|(_, ch)| ch.fits(grp.samples))
                    .filter_map(|(ci, ch)| inval_bit(grp, ch).map(|(byte, mask)| (ci, byte, mask)))
                    .collect()
            })
            .collect();
        if targets.is_empty() && watch.iter().all(Vec::is_empty) {
            continue;
        }
        let mut hashers: HashMap<usize, ChunkedHasher> = targets
            .iter()
            .map(|&(pos, _)| (pos, ChunkedHasher::default()))
            .collect();
        // (byte offset, byte length, invalidation bit) of each master.
        type Span = (usize, usize, Option<(usize, u8)>);
        let spans: HashMap<usize, Span> = targets
            .iter()
            .map(|&(pos, g)| {
                let grp = &src.groups[g];
                let ch = &grp.channels[master_of[g].unwrap()];
                (
                    pos,
                    (ch.byte_offset as usize, ch.byte_len() as usize, inval_bit(grp, ch)),
                )
            })
            .collect();
        let mut found: Vec<Vec<usize>> = vec![Vec::new(); d.groups.len()];
        stream_records(reader, src, dgi, chunk, |pos, rec| {
            if let (Some(h), Some(&(o, l, inval))) = (hashers.get_mut(&pos), spans.get(&pos)) {
                h.write(&rec[o..o + l]);
                if let Some((byte, mask)) = inval {
                    h.write(&[u8::from(rec[byte] & mask != 0)]);
                }
            }
            let w = &mut watch[pos];
            if !w.is_empty() {
                // Stop watching a channel once one invalid sample is seen.
                w.retain(|&(ci, byte, mask)| {
                    let set = rec[byte] & mask != 0;
                    if set {
                        found[pos].push(ci);
                    }
                    !set
                });
            }
            Ok(())
        })?;
        for (pos, cis) in found.into_iter().enumerate() {
            invalid.extend(cis.into_iter().map(|ci| (d.groups[pos], ci)));
        }
        for (pos, g) in targets {
            hashes.insert(g, hashers.remove(&pos).unwrap().finish());
        }
    }

    for group in candidates {
        let mut firsts: Vec<usize> = Vec::new();
        for g in group {
            match firsts.iter().find(|&&f| hashes[&f] == hashes[&g]) {
                Some(&f) => rep[g] = f,
                None => firsts.push(g),
            }
        }
    }
    Ok(invalid)
}

/// 128-bit content hash that does not depend on how the input is split.
#[derive(Default)]
struct ChunkedHasher {
    buf: Vec<u8>,
    a: std::collections::hash_map::DefaultHasher,
    b: std::collections::hash_map::DefaultHasher,
    len: u64,
}

impl ChunkedHasher {
    const BLOCK: usize = 64 * 1024;

    fn write(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        self.len += bytes.len() as u64;
        if self.buf.len() >= Self::BLOCK {
            self.drain();
        }
    }

    fn drain(&mut self) {
        self.a.write(&self.buf);
        self.b.write_u64(0x9e37_79b9_7f4a_7c15);
        self.b.write(&self.buf);
        self.buf.clear();
    }

    fn finish(mut self) -> (u64, u64) {
        self.drain();
        self.a.write_u64(self.len);
        (self.a.finish(), self.b.finish())
    }
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// Growable metadata region starting at absolute offset `base`.
struct MetaBuf {
    base: u64,
    buf: Vec<u8>,
}

impl MetaBuf {
    fn new(base: u64) -> Self {
        Self { base, buf: Vec::new() }
    }

    fn end(&self) -> u64 {
        self.base + self.buf.len() as u64
    }

    fn reserve(&mut self, len: u64) -> u64 {
        let addr = align8(self.end());
        self.buf.resize((addr + len - self.base) as usize, 0);
        addr
    }

    fn alloc(&mut self, bytes: &[u8]) -> u64 {
        let addr = self.reserve(bytes.len() as u64);
        self.put(addr, bytes);
        addr
    }

    fn put(&mut self, addr: u64, bytes: &[u8]) {
        let start = (addr - self.base) as usize;
        self.buf[start..start + bytes.len()].copy_from_slice(bytes);
    }
}

/// MDF 4.1 always stores `cc_phy_range_min` / `cc_phy_range_max` between the
/// 8 fixed data bytes and `cc_val`. Older mf4-rs versions left them out of
/// linear conversions, which spec readers (asammdf) then drop; add them
/// (zero, flag bit 1 unchanged, i.e. not valid) so a copied block is valid.
/// Only the exact length that writer produced is repaired: any other short
/// block stays as it is (and still fails to parse) rather than being turned
/// into wrong values.
fn insert_missing_cc_range(data: &mut Vec<u8>) {
    if data.len() < 8 {
        return;
    }
    let val_count = u16::from_le_bytes([data[6], data[7]]) as usize;
    if data.len() == 8 + val_count * 8 {
        data.splice(8..8, [0u8; 16]);
    }
}

/// Deep-copies metadata blocks (`##TX`, `##MD`, `##CC`, `##SI`, `##FH`),
/// remapping their links; each source block is copied once.
#[derive(Default)]
struct Copier {
    memo: HashMap<u64, u64>,
    /// Bytes copied so far, and the end of the last block copied (in the source).
    copied: u64,
    end: u64,
    visiting: HashSet<u64>,
}

/// Position of `cc_cc_inverse` among a `##CC` block's links; the ones after it
/// are its `cc_ref`s.
const CC_INVERSE: usize = 3;

impl Copier {
    fn copy<R>(&mut self, reader: &mut R, buf: &mut MetaBuf, addr: u64) -> Result<u64, MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        self.copy_inner(reader, buf, addr, 0)
    }

    /// Copy a channel's conversion. One that no reader can use is an error:
    /// without the conversion the raw values would pass for physical ones.
    fn copy_conversion<R>(&mut self, reader: &mut R, buf: &mut MetaBuf, addr: u64) -> Result<u64, MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        let copy = self.copy(reader, buf, addr)?;
        if copy == 0 && addr != 0 {
            let actual = read_header(reader, addr)?.id;
            return Err(match actual.as_str() {
                "##CC" => MdfError::ConversionChainCycle { address: addr },
                _ => MdfError::BlockIDError {
                    actual,
                    expected: "##CC".into(),
                },
            });
        }
        Ok(copy)
    }

    fn copy_inner<R>(&mut self, reader: &mut R, buf: &mut MetaBuf, addr: u64, depth: usize) -> Result<u64, MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        if addr == 0 {
            return Ok(0);
        }
        if let Some(&out) = self.memo.get(&addr) {
            return Ok(out);
        }
        if depth > MAX_COPY_DEPTH {
            return Err(MdfError::ConversionChainTooDeep {
                max_depth: MAX_COPY_DEPTH,
            });
        }
        if self.visiting.contains(&addr) {
            return Ok(0);
        }
        // As for cut and merge, a link outside the file is dropped (or refused,
        // by a conversion).
        let mut blk = match read_block(reader, addr) {
            Err(MdfError::TooShortBuffer { .. }) => return Ok(0),
            block => block?,
        };
        match &blk.id {
            b"##TX" | b"##MD" | b"##CC" | b"##SI" => {}
            // Chains (`next` links) are walked iteratively by the caller.
            // (`##AT` blocks are streamed by `copy_attachments` instead.)
            b"##FH" => {
                if let Some(next) = blk.links.first_mut() {
                    *next = 0;
                }
            }
            _ => return Ok(0),
        }
        self.visiting.insert(addr);
        self.count(addr, HDR + blk.links.len() as u64 * 8 + blk.data.len() as u64)?;
        let is_cc = &blk.id == b"##CC";
        let mut inverse = 0;
        for (i, l) in blk.links.iter_mut().enumerate() {
            if is_cc && i == CC_INVERSE {
                inverse = std::mem::take(l);
                continue;
            }
            if is_cc && i > CC_INVERSE && self.visiting.contains(l) {
                return Err(MdfError::ConversionChainCycle { address: *l });
            }
            let copy = self.copy_inner(reader, buf, *l, depth + 1)?;
            if is_cc && i > CC_INVERSE && copy == 0 && *l != 0 {
                return Err(MdfError::broken_reference(addr, *l));
            }
            *l = copy;
        }
        self.visiting.remove(&addr);
        if is_cc {
            insert_missing_cc_range(&mut blk.data);
        }
        let out = buf.alloc(&assemble(&blk.id, &blk.links, &blk.data));
        self.memo.insert(addr, out);
        if inverse != 0 {
            // Last, because the inverse may name this block as its own. No
            // reader follows this link, so a broken one is dropped.
            match self.copy_inner(reader, buf, inverse, depth + 1) {
                Ok(copy) => buf.put(out + HDR + CC_INVERSE as u64 * 8, &copy.to_le_bytes()),
                Err(
                    MdfError::ConversionChainCycle { .. }
                    | MdfError::ConversionChainTooDeep { .. }
                    | MdfError::BlockLinkError(_),
                ) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Count a copied source block. Blocks do not overlap, so the copies
    /// cannot exceed the file's length unless block lengths are forged.
    fn count(&mut self, addr: u64, len: u64) -> Result<(), MdfError> {
        self.copied = self.copied.saturating_add(len);
        self.end = self.end.max(addr.saturating_add(len));
        if self.copied > self.end {
            return Err(err(format!("block at {addr:#x} overlaps another one")));
        }
        Ok(())
    }

    /// Copy a `next`-linked `##FH` chain; returns the first and last
    /// copied addresses.
    fn copy_chain<R>(&mut self, reader: &mut R, buf: &mut MetaBuf, mut addr: u64) -> Result<(u64, u64), MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        let (mut first, mut last) = (0u64, 0u64);
        let mut seen = HashSet::new();
        while addr != 0 && seen.insert(addr) {
            let next = read_block(reader, addr)?.links.first().copied().unwrap_or(0);
            let out = self.copy(reader, buf, addr)?;
            if out == 0 {
                break;
            }
            if last != 0 {
                buf.put(last + HDR, &out.to_le_bytes());
            } else {
                first = out;
            }
            last = out;
            addr = next;
        }
        Ok((first, last))
    }
}

/// Placement of one run of data blocks (`##DV` values or `##DI`
/// invalidation bytes) written back to back.
struct Geometry {
    block_id: [u8; 4],
    /// Payload bytes per block (all but the last; a multiple of 8).
    block_payload: u64,
    n_blocks: u64,
    total_bytes: u64,
    data_addr: u64,
}

impl Geometry {
    /// `records` records of `record_size` bytes, `per_block` records per block.
    fn new(block_id: &[u8; 4], record_size: u64, records: u64, per_block: u64) -> Self {
        let total = record_size * records;
        let payload = per_block * record_size;
        let (block_payload, n_blocks) = match total {
            0 => (0, 0),
            t if t <= payload => (t, 1),
            t => (payload, t.div_ceil(payload)),
        };
        Geometry {
            block_id: *block_id,
            block_payload,
            n_blocks,
            total_bytes: total,
            data_addr: 0,
        }
    }

    fn block_addr(&self, i: u64) -> u64 {
        self.data_addr + i * (HDR + self.block_payload)
    }

    fn block_len(&self, i: u64) -> u64 {
        if i + 1 < self.n_blocks {
            self.block_payload
        } else {
            self.total_bytes - i * self.block_payload
        }
    }

    /// Place the blocks at `cursor`; returns the (aligned) end.
    fn place(&mut self, cursor: u64) -> u64 {
        if self.n_blocks == 0 {
            return cursor;
        }
        self.data_addr = cursor;
        align8(self.block_addr(self.n_blocks - 1) + HDR + self.block_len(self.n_blocks - 1))
    }

    fn links(&self) -> Vec<u64> {
        (0..self.n_blocks).map(|b| self.block_addr(b)).collect()
    }
}

/// Final placement of one output group.
struct PlacedGroup {
    out: OutGroup,
    /// Records per data block (all but the last).
    per_block: u64,
    values: Geometry,
    /// `##DI` blocks, for a column that keeps invalidation bytes.
    inval: Option<Geometry>,
    sd_addr: u64,
    sd_len: Option<u64>,
}

impl PlacedGroup {
    fn n_blocks(&self) -> u64 {
        self.values.n_blocks.max(self.inval.as_ref().map_or(0, |g| g.n_blocks))
    }
}

/// Source bytes copied verbatim to the output in chunks.
struct StreamCopy {
    from: u64,
    to: u64,
    len: u64,
}

struct Layout {
    groups: Vec<PlacedGroup>,
    /// Pre-built metadata to write verbatim: `(address, bytes)`.
    fixed_writes: Vec<(u64, Vec<u8>)>,
    /// Large payloads (embedded attachments) streamed from the source.
    copies: Vec<StreamCopy>,
    metadata_end: u64,
    file_size: u64,
}

/// Refuse channels that share so many bytes, each getting a copy, that a
/// small file would make an output of any size. The smallest legal channel
/// grows 8-fold: one bit becomes a byte.
fn check_growth(src: &Source, placed: &[PlacedGroup]) -> Result<(), MdfError> {
    let sum = |blocks: &[SrcBlock]| blocks.iter().fold(0u64, |n, b| n.saturating_add(b.len));
    let mut source = src.dgs.iter().fold(0u64, |n, d| n.saturating_add(sum(&d.blocks)));
    let (mut output, mut signals) = (0u64, HashSet::new());
    for p in placed {
        // A virtual channel's zeros have a limit of their own.
        if src.groups[p.out.src_group].channels[p.out.channel].is_virtual() {
            continue;
        }
        let bytes = p.out.records.saturating_mul(p.out.data_bytes as u64);
        let signal = sum(&p.out.sd_blocks);
        output = output.saturating_add(bytes).saturating_add(signal);
        if p.out.sd_blocks.first().is_some_and(|b| signals.insert(b.data_offset)) {
            source = source.saturating_add(signal);
        }
    }
    if !CopyBudget::for_metadata(source.saturating_mul(16)).take(output) {
        return Err(MdfError::Unsupported(
            "the channels share more data than can be copied for each".into(),
        ));
    }
    Ok(())
}

fn build_layout<R>(
    reader: &mut R,
    src: &Source,
    plan: Vec<OutGroup>,
    options: &ColumnOptions,
) -> Result<Layout, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    const ID_LEN: u64 = 64;
    const HD_LEN: u64 = 104;
    let mut meta = MetaBuf::new(ID_LEN + HD_LEN);
    let mut copier = Copier::default();

    // File-level metadata: header comment, file history (+ our own entry).
    let hd_comment = copier.copy(reader, &mut meta, src.hd.links[5])?;
    let (mut fh_first, fh_last) = copier.copy_chain(reader, &mut meta, src.hd.links[1])?;
    let fh_md = meta.alloc(
        &MetadataBlock::new(&file_history_comment(
            "Converted to column-oriented MDF 4.20 (one signal per channel group, shared time channels)",
        ))
        .to_bytes()?,
    );
    let fh = FileHistoryBlock {
        comment_addr: fh_md,
        time_ns: now_ns(),
        ..Default::default()
    };
    let our_fh = meta.alloc(&fh.to_bytes()?);
    if fh_last != 0 {
        meta.put(fh_last + HDR, &our_fh.to_le_bytes());
    } else {
        fh_first = our_fh;
    }

    // Metadata referenced by each output group (shared blocks copied once).
    struct GroupMeta {
        dg_comment: u64,
        cg_links: [u64; 3], // acq name, acq source, comment
        cn_links: [u64; 5], // name, source, conversion, unit, comment
    }
    let mut metas = Vec::with_capacity(plan.len());
    for og in &plan {
        let g = &src.groups[og.src_group];
        let ch = &g.channels[og.channel];
        let mut cg_links = [0u64; 3];
        for (slot, &l) in cg_links.iter_mut().zip(&[g.links[2], g.links[3], g.links[5]]) {
            *slot = copier.copy(reader, &mut meta, l)?;
        }
        let cn_links = [
            copier.copy(reader, &mut meta, ch.links[2])?,
            copier.copy(reader, &mut meta, ch.links[3])?,
            copier.copy_conversion(reader, &mut meta, ch.links[4])?,
            copier.copy(reader, &mut meta, ch.links[6])?,
            copier.copy(reader, &mut meta, ch.links[7])?,
        ];
        metas.push(GroupMeta {
            dg_comment: copier.copy(reader, &mut meta, src.dgs[g.dg].comment)?,
            cg_links,
            cn_links,
        });
    }

    // Data placement: compute block geometry per group.
    let mut placed: Vec<PlacedGroup> = plan
        .into_iter()
        .map(|out| {
            let rs = out.data_bytes as u64;
            // Whole records per block, payloads a multiple of 8 so the blocks
            // of one signal sit back to back without padding: `step` records
            // for the values, and a multiple of 8 records when a ##DI block
            // (one byte per record) pairs with each ##DV.
            let step = if out.inval { 8 } else { 8 / gcd(rs.max(1), 8) };
            let per_block = ((options.block_size / rs.max(1)) / step * step).max(step);
            let values = Geometry::new(b"##DV", rs, out.records, per_block);
            let inval = out.inval.then(|| Geometry::new(b"##DI", 1, out.records, per_block));
            PlacedGroup {
                out,
                per_block,
                values,
                inval,
                sd_addr: 0,
                sd_len: None,
            }
        })
        .collect();

    check_growth(src, &placed)?;

    // Structural blocks, in output order: DG, CG, CN (+ DL).
    struct Addrs {
        dg: u64,
        cg: u64,
        cn: u64,
        dl: u64,
    }
    let mut addrs = Vec::with_capacity(placed.len());
    for p in &placed {
        let dg = meta.reserve(64);
        let cg = meta.reserve(if p.out.master.is_some() { 112 } else { 104 });
        let cn = meta.reserve(160);
        // Data is always referenced through an equal-length list (even for a
        // single block), so readers learn every block size from the metadata
        // prefix and never have to read a header in the data region: an
        // ##LD (MDF 4.2) pairing ##DV and ##DI blocks for a column with
        // invalidation bytes, an ##DL of ##DV blocks otherwise.
        let n = p.n_blocks();
        let dl = match (n, p.inval.is_some()) {
            (0, _) => 0,
            (n, true) => meta.reserve(ListDataBlock::equal_len(n, true)),
            (n, false) => meta.reserve(HDR + (n + 1) * 8 + 16),
        };
        addrs.push(Addrs { dg, cg, cn, dl });
    }
    let metadata_end = align8(meta.end());

    let mut cursor = metadata_end;
    for p in placed.iter_mut() {
        cursor = p.values.place(cursor);
        if let Some(inval) = p.inval.as_mut() {
            cursor = inval.place(cursor);
        }
        if p.out.vlsd {
            let len: u64 = p.out.sd_blocks.iter().map(|b| b.len).sum();
            p.sd_addr = cursor;
            p.sd_len = Some(len);
            cursor = align8(cursor + HDR + len);
        }
    }

    // Attachments go after the data so they never bloat the metadata prefix.
    let mut tail = Vec::new();
    let mut copies = Vec::new();
    let (at_first, file_size) = copy_attachments(reader, &mut copier, src.hd.links[3], cursor, &mut tail, &mut copies)?;

    // Fill in the structural blocks.
    for (i, (p, a)) in placed.iter().zip(&addrs).enumerate() {
        let m = &metas[i];
        let g = &src.groups[p.out.src_group];
        let ch = &g.channels[p.out.channel];
        let next_dg = addrs.get(i + 1).map_or(0, |n| n.dg);
        let data_link = a.dl;

        let mut dg_data = [0u8; 8];
        dg_data[0] = 0; // record id size
        meta.put(
            a.dg,
            &assemble(b"##DG", &[next_dg, a.cg, data_link, m.dg_comment], &dg_data),
        );

        let mut cg_links = vec![0, a.cn, m.cg_links[0], m.cg_links[1], 0, m.cg_links[2]];
        let mut flags = g.flags & !(CG_FLAG_VLSD | CG_FLAG_REMOTE_MASTER | CG_FLAG_BUS_EVENTS);
        if let Some(t) = p.out.master {
            cg_links.push(addrs[t].cg);
            flags |= CG_FLAG_REMOTE_MASTER;
        }
        let mut cg_data = Vec::with_capacity(32);
        cg_data.extend_from_slice(&0u64.to_le_bytes()); // record id
        cg_data.extend_from_slice(&p.out.records.to_le_bytes());
        cg_data.extend_from_slice(&flags.to_le_bytes());
        cg_data.extend_from_slice(&g.path_separator.to_le_bytes());
        cg_data.extend_from_slice(&0u32.to_le_bytes());
        cg_data.extend_from_slice(&p.out.data_bytes.to_le_bytes());
        cg_data.extend_from_slice(&u32::from(p.out.inval).to_le_bytes());
        meta.put(a.cg, &assemble(b"##CG", &cg_links, &cg_data));

        let mut cn_data = ch.data[..72].to_vec();
        let mut cn_type = ch.channel_type;
        if cn_type == 5 {
            cn_type = 0; // maximum-length channel: keep the full bytes, drop the size link
        }
        cn_data[0] = cn_type;
        cn_data[4..8].copy_from_slice(&0u32.to_le_bytes()); // byte offset
        let mut cn_flags = ch.flags & !CN_FLAG_DEFAULT_X;
        if !p.out.inval {
            cn_flags &= !CN_FLAG_INVAL_BIT_VALID;
        }
        cn_data[12..16].copy_from_slice(&cn_flags.to_le_bytes());
        cn_data[16..20].copy_from_slice(&0u32.to_le_bytes()); // invalidation bit position
        cn_data[22..24].copy_from_slice(&0u16.to_le_bytes()); // attachment count
        let sd_link = if p.sd_len.is_some() { p.sd_addr } else { 0 };
        let cn_links = [
            0,
            0,
            m.cn_links[0],
            m.cn_links[1],
            m.cn_links[2],
            sd_link,
            m.cn_links[3],
            m.cn_links[4],
        ];
        meta.put(a.cn, &assemble(b"##CN", &cn_links, &cn_data));

        if a.dl != 0 {
            let bytes = match &p.inval {
                Some(inval) => {
                    ListDataBlock::new_equal(p.values.links(), Some(inval.links()), p.per_block).to_bytes()?
                }
                None => DataListBlock::new_equal(p.values.links(), p.values.block_payload).to_bytes()?,
            };
            meta.put(a.dl, &bytes);
        }
    }

    // ##ID + ##HD.
    let id = IdentificationBlock {
        version_identifier: "4.20    ".into(),
        version_number: 420,
        ..Default::default()
    };
    let first_dg = addrs.first().map_or(0, |a| a.dg);
    // Always the 104-byte MDF 4 ##HD (32-byte data section): the metadata
    // region is placed right after it.
    let mut hd_data = src.hd.data[..src.hd.data.len().min(32)].to_vec();
    hd_data.resize(32, 0);
    let hd = assemble(b"##HD", &[first_dg, fh_first, 0, at_first, 0, hd_comment], &hd_data);

    let mut fixed_writes = vec![(0, id.to_bytes()?), (64, hd)];
    let MetaBuf { base, buf } = meta;
    fixed_writes.push((base, buf));
    fixed_writes.extend(tail);
    Ok(Layout {
        groups: placed,
        fixed_writes,
        copies,
        metadata_end,
        file_size,
    })
}

/// Size of the fixed part of an `##AT` data section (flags, creator index,
/// reserved, MD5, original and embedded size) before the embedded payload.
const AT_FIXED_DATA: u64 = 40;

/// Lay out the `##AT` chain starting at `addr` from output offset `cursor`.
///
/// Each attachment's header, links and fixed fields (plus the `##TX`/`##MD`
/// blocks it references) go to `writes`; its embedded payload, which can be
/// arbitrarily large, is recorded in `copies` and streamed later. Returns the
/// first copied attachment's address and the end of the laid-out region.
fn copy_attachments<R>(
    reader: &mut R,
    copier: &mut Copier,
    mut addr: u64,
    mut cursor: u64,
    writes: &mut Vec<(u64, Vec<u8>)>,
    copies: &mut Vec<StreamCopy>,
) -> Result<(u64, u64), MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let mut first = 0u64;
    // Index into `writes` of the previous attachment (to patch its `next`).
    let mut prev: Option<usize> = None;
    let mut seen = HashSet::new();
    while addr != 0 && seen.insert(addr) {
        let header = read_header(reader, addr)?;
        if header.id != "##AT" {
            break;
        }
        let links_len = header
            .links_nr
            .checked_mul(8)
            .and_then(|l| l.checked_add(HDR))
            .filter(|&l| header.links_nr >= 4 && l <= header.block_len && l <= MAX_METADATA_BLOCK)
            .ok_or_else(|| err(format!("##AT block at {addr:#x} has an inconsistent link count")))?;
        let fixed_len = header.block_len.min(links_len + AT_FIXED_DATA);
        let mut fixed = reader.read_range(addr, fixed_len)?;
        // The output is sized before the payload is read: check that it exists.
        reader.read_range(addr.saturating_add(header.block_len - 1), 1)?;
        copier.count(addr, header.block_len)?;
        let next = u64_at(&fixed, HDR as usize);

        // Referenced metadata (file name, MIME type, comment) first.
        let mut refs = MetaBuf::new(cursor);
        fixed[HDR as usize..HDR as usize + 8].copy_from_slice(&0u64.to_le_bytes());
        for i in 1..header.links_nr as usize {
            let at = HDR as usize + i * 8;
            let out = copier.copy(reader, &mut refs, u64_at(&fixed, at))?;
            fixed[at..at + 8].copy_from_slice(&out.to_le_bytes());
        }
        cursor = align8(refs.end());
        if !refs.buf.is_empty() {
            writes.push((refs.base, refs.buf));
        }

        let out = cursor;
        if let Some(p) = prev {
            writes[p].1[HDR as usize..HDR as usize + 8].copy_from_slice(&out.to_le_bytes());
        } else {
            first = out;
        }
        prev = Some(writes.len());
        writes.push((out, fixed));
        if header.block_len > fixed_len {
            copies.push(StreamCopy {
                from: addr + fixed_len,
                to: out + fixed_len,
                len: header.block_len - fixed_len,
            });
        }
        cursor = align8(out + header.block_len);
        addr = next;
    }
    Ok((first, cursor))
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

// ---------------------------------------------------------------------------
// Data streaming
// ---------------------------------------------------------------------------

/// Buffered writer for one run of data blocks (a column's values or its
/// invalidation bytes); inserts the block headers at the pre-computed
/// positions.
struct ColumnStream<'a> {
    geom: &'a Geometry,
    written: u64,
    buf: Vec<u8>,
    cap: usize,
}

impl ColumnStream<'_> {
    #[inline]
    fn push<S: ColumnSink + ?Sized>(&mut self, bytes: &[u8], sink: &mut S) -> Result<(), MdfError> {
        self.buf.extend_from_slice(bytes);
        if self.buf.len() >= self.cap {
            self.flush(sink)?;
        }
        Ok(())
    }

    fn flush<S: ColumnSink + ?Sized>(&mut self, sink: &mut S) -> Result<(), MdfError> {
        let g = self.geom;
        if self.written + self.buf.len() as u64 > g.total_bytes {
            return Err(err("more records than counted while streaming"));
        }
        let mut rest: &[u8] = &self.buf;
        while !rest.is_empty() {
            let block = self.written / g.block_payload;
            let pos = self.written % g.block_payload;
            let addr = g.block_addr(block);
            if pos == 0 {
                sink.write_at(addr, &block_header_bytes(&g.block_id, HDR + g.block_len(block), 0))?;
            }
            let n = ((g.block_len(block) - pos) as usize).min(rest.len());
            sink.write_at(addr + HDR + pos, &rest[..n])?;
            self.written += n as u64;
            rest = &rest[n..];
        }
        self.buf.clear();
        Ok(())
    }
}

/// How to extract one output column from a source record.
struct Extract {
    /// Stream of the values (`None` for a byte-less column).
    stream: Option<usize>,
    offset: usize,
    /// Bytes in the source record; 0 stands for a column of zero bytes.
    len: usize,
    /// Stream of the invalidation bytes, and the `(byte index in the record
    /// after the id, bit mask)` of the source invalidation bit.
    inval: Option<(usize, usize, u8)>,
}

fn stream_data<R, S>(
    reader: &mut R,
    src: &Source,
    layout: &Layout,
    options: &ColumnOptions,
    chunk: usize,
    sink: &mut S,
) -> Result<(), MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
    S: ColumnSink + ?Sized,
{
    // Output groups fed by each source group (time groups once, by their
    // representative source group).
    let mut by_src: Vec<Vec<&PlacedGroup>> = (0..src.groups.len()).map(|_| Vec::new()).collect();
    for p in &layout.groups {
        by_src[p.out.src_group].push(p);
    }
    for (dgi, d) in src.dgs.iter().enumerate() {
        let mut streams: Vec<ColumnStream> = Vec::new();
        let mut extracts: Vec<Vec<Extract>> = (0..d.groups.len()).map(|_| Vec::new()).collect();
        for (pos, &p) in d
            .groups
            .iter()
            .enumerate()
            .flat_map(|(pos, &g)| by_src[g].iter().map(move |p| (pos, p)))
        {
            let g = &src.groups[p.out.src_group];
            let ch = &g.channels[p.out.channel];
            fn add<'a>(streams: &mut Vec<ColumnStream<'a>>, geom: &'a Geometry) -> usize {
                streams.push(ColumnStream {
                    geom,
                    written: 0,
                    buf: Vec::new(),
                    cap: 0,
                });
                streams.len() - 1
            }
            let stream = (p.values.total_bytes > 0).then(|| add(&mut streams, &p.values));
            let inval = match (&p.inval, inval_bit(g, ch)) {
                (Some(geom), Some((byte, mask))) if geom.total_bytes > 0 => Some((add(&mut streams, geom), byte, mask)),
                _ => None,
            };
            if stream.is_none() && inval.is_none() {
                continue;
            }
            extracts[pos].push(Extract {
                stream,
                offset: ch.byte_offset as usize,
                len: ch.byte_len() as usize,
                inval,
            });
        }

        if !streams.is_empty() {
            let cap = (options.memory_budget / streams.len() as u64).clamp(
                MIN_STREAM_BUFFER as u64,
                (options.block_size.max(MIN_STREAM_BUFFER as u64)).min(1 << 30),
            ) as usize;
            for s in streams.iter_mut() {
                s.cap = cap;
                s.buf.reserve(cap.min(s.geom.total_bytes as usize) + 64);
            }
            stream_records(reader, src, dgi, chunk, |pos, rec| {
                for e in &extracts[pos] {
                    if let Some(s) = e.stream {
                        let value = if e.len == 0 {
                            &[0][..]
                        } else {
                            &rec[e.offset..e.offset + e.len]
                        };
                        streams[s].push(value, sink)?;
                    }
                    if let Some((s, byte, mask)) = e.inval {
                        streams[s].push(&[u8::from(rec[byte] & mask != 0)], sink)?;
                    }
                }
                Ok(())
            })?;
            if d.groups.iter().all(|&g| !stores_records(src, &src.groups[g])) {
                // No record to stream: only the zero bytes of such columns.
                for s in streams.iter_mut() {
                    let mut left = s.geom.total_bytes;
                    while left > 0 {
                        let n = left.min(MIN_STREAM_BUFFER as u64);
                        s.push(&[0; MIN_STREAM_BUFFER][..n as usize], sink)?;
                        left -= n;
                    }
                }
            }
            for s in streams.iter_mut() {
                s.flush(sink)?;
                if s.written != s.geom.total_bytes {
                    return Err(err(format!(
                        "record count changed while streaming ({} of {} bytes)",
                        s.written, s.geom.total_bytes
                    )));
                }
            }
        }

        // VLSD signal data: copy each channel's ##SD stream verbatim right
        // after its records, so the inline offsets stay valid.
        for p in d.groups.iter().flat_map(|&g| &by_src[g]) {
            let Some(sd_len) = p.sd_len else { continue };
            sink.write_at(p.sd_addr, &block_header_bytes(b"##SD", HDR + sd_len, 0))?;
            let mut at = p.sd_addr + HDR;
            for b in &p.out.sd_blocks {
                if b.zip.is_some() {
                    // Compressed signal data is written out inflated.
                    let data = read_src(reader, b, 0, b.len, &mut Inflated::default())?;
                    sink.write_at(at, &data)?;
                } else {
                    copy_range(reader, sink, b.data_offset, at, b.len, chunk)?;
                }
                at += b.len;
            }
        }
    }
    Ok(())
}

/// Copy `len` source bytes at `from` to output offset `to`, `chunk` at a time.
fn copy_range<R, S>(reader: &mut R, sink: &mut S, from: u64, to: u64, len: u64, chunk: usize) -> Result<(), MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
    S: ColumnSink + ?Sized,
{
    let mut off = 0;
    while off < len {
        let n = (len - off).min(chunk as u64);
        sink.write_at(to + off, &reader.read_range(from + off, n)?)?;
        off += n;
    }
    Ok(())
}
