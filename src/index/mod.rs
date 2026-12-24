//! MDF File Indexing System
//!
//! This module provides functionality to create lightweight indexes of MDF files
//! that can be serialized to JSON and used later to read specific channel data
//! without parsing the entire file structure.

mod build;
mod byte_ranges;
mod decode;
mod lookup;
mod persist;
mod read;
mod sections;

pub use crate::attachment::IndexedAttachment;
pub use crate::blocks::conversion::{ConversionBlock, ConversionType};
#[cfg(feature = "http")]
pub use crate::io::HttpRangeReader;
pub use crate::io::{ByteRangeReader, CachingRangeReader, SliceRangeReader};
#[cfg(not(target_arch = "wasm32"))]
pub use crate::io::{FileRangeReader, MmapRangeReader};
pub use read::MdfReader;

use crate::blocks::common::{BlockHeader, DataType};
use crate::blocks::dz_block::DzInfo;
use crate::error::MdfError;
use crate::types::{ChannelInfo, SourceInfo};
use serde::{Deserialize, Serialize};

/// Represents the location and metadata of data blocks in the file
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DataBlockInfo {
    /// File offset where the data block starts
    pub file_offset: u64,
    /// Size of the data block in bytes
    pub size: u64,
    /// Whether this is a compressed block (DZ)
    pub is_compressed: bool,
    /// For a compressed (`##DZ`) block: the length of its data section once
    /// inflated (`dz_org_data_length`) — what its records occupy in the
    /// group's byte stream. `None` for an uncompressed block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncompressed_size: Option<u64>,
}

/// Most bytes the blocks of one list may claim, so that sums never overflow.
const MAX_CLAIMED_BYTES: u64 = 1 << 60;

/// Refuse `blocks` that overlap or are listed repeatedly. The last one may
/// reach past the end of a file that was cut off: what is there can be read.
fn check_block_sizes<'a>(
    blocks: impl Iterator<Item = &'a DataBlockInfo> + Clone,
    file_size: u64,
) -> Result<(), MdfError> {
    let claimed = blocks.clone().fold(0u64, |n, b| n.saturating_add(b.size));
    if claimed > MAX_CLAIMED_BYTES {
        return Err(MdfError::InvalidFile(format!(
            "a data block list claims an impossible {claimed} bytes"
        )));
    }
    crate::blocks::common::check_stored_lengths(blocks.map(|b| b.size_in(file_size)), file_size)
}

impl DataBlockInfo {
    /// Bytes of the block that a file of `file_size` bytes (0 = not known)
    /// holds: fewer than `size` when the file was cut off.
    fn size_in(&self, file_size: u64) -> u64 {
        match file_size {
            0 => self.size,
            _ => self.size.min(file_size.saturating_sub(self.file_offset)),
        }
    }

    /// An uncompressed block of `size` bytes (header included) at `file_offset`.
    fn plain(file_offset: u64, size: u64) -> Self {
        DataBlockInfo {
            file_offset,
            size,
            is_compressed: false,
            uncompressed_size: None,
        }
    }

    /// The block at `addr` whose 24-byte header is `header`: a `##DZ` block
    /// replacing one of `ids` (its fixed fields read from `dz`, the block's
    /// first [`DZ_HEADER_LEN`] bytes), or an uncompressed one.
    fn from_header(addr: u64, header: &BlockHeader, dz: Option<&[u8]>, ids: &[&str]) -> Result<Self, MdfError> {
        if header.id != "##DZ" {
            return Ok(Self::plain(addr, header.block_len));
        }
        let info = DzInfo::from_bytes(dz.unwrap_or(&[]))?;
        info.expect_org(ids)?;
        Ok(DataBlockInfo {
            file_offset: addr,
            size: header.block_len,
            is_compressed: true,
            uncompressed_size: Some(info.org_data_length),
        })
    }
}

/// A group's record layout, used to size equal-length lists without reading
/// their blocks.
#[derive(Clone, Copy)]
struct RecordLayout {
    records: u64,
    /// Record id + data bytes.
    data_bytes: u64,
    invalidation_bytes: u64,
}

/// Channel metadata needed for decoding values
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct IndexedChannel {
    /// Channel name
    pub name: Option<String>,
    /// Physical unit
    pub unit: Option<String>,
    /// Channel comment (`##TX` text, or the raw `##MD` XML)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Position of the channel's signal source in [`MdfIndex::sources`], or
    /// `None` when it has none. Indexes saved before sources were indexed
    /// load without any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<usize>,
    /// Data type of the channel
    pub data_type: DataType,
    /// Byte offset within each record
    pub byte_offset: u32,
    /// Bit offset within the byte
    pub bit_offset: u8,
    /// Number of bits for this channel
    pub bit_count: u32,
    /// Channel type (0=data, 1=VLSD, 2=master, etc.)
    pub channel_type: u8,
    /// Channel flags (includes invalidation bit flags)
    pub flags: u32,
    /// Position of invalidation bit within invalidation bytes
    pub pos_invalidation_bit: u32,
    /// Conversion block for unit conversion (if any).
    ///
    /// May be `None` even when the channel *has* a conversion: index builds
    /// that read a file over the network ([`MdfIndex::from_url`] /
    /// [`MdfIndex::from_range_reader`]) do **not** fetch and resolve the
    /// conversion block up front — they only record its file offset in
    /// [`conversion_addr`](Self::conversion_addr) and resolve it lazily on the
    /// first value read. Indexes built from a local file or an in-memory buffer
    /// still resolve eagerly, so this stays populated for them. Read paths
    /// prefer a resolved conversion here and otherwise fall back to
    /// `conversion_addr`.
    pub conversion: Option<ConversionBlock>,
    /// File offset of the channel's `##CC` conversion block (0 = none).
    ///
    /// Recorded so the conversion can be resolved lazily at read time when it
    /// was not resolved during index building (the remote / range-reader
    /// path). Defaults to 0 for older serialized indexes, which carry the fully
    /// resolved [`conversion`](Self::conversion) instead.
    #[serde(default)]
    pub conversion_addr: u64,
    /// For VLSD channels: address of signal data blocks
    pub vlsd_data_address: Option<u64>,
    /// For VLSD channels: locations of the ##SD fragments in chain order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vlsd_data_blocks: Vec<DataBlockInfo>,
}

impl IndexedChannel {
    /// `true` if this is the group's master channel (usually time): a
    /// regular (`cn_type` 2) or virtual (`cn_type` 3) master.
    pub fn is_master(&self) -> bool {
        self.channel_type == 2 || self.channel_type == 3
    }

    /// `true` for a virtual channel (`cn_type` 3 master or 6 data): it stores
    /// no bytes, its raw value is the record index.
    pub fn is_virtual(&self) -> bool {
        self.channel_type == 3 || self.channel_type == 6
    }

    /// This channel's metadata as a plain [`ChannelInfo`]; `sources` is the
    /// index's source table ([`MdfIndex::sources`]) that
    /// [`source`](Self::source) points into.
    pub fn info(&self, sources: &[SourceInfo]) -> ChannelInfo {
        ChannelInfo {
            name: self.name.clone(),
            unit: self.unit.clone(),
            comment: self.comment.clone(),
            data_type: self.data_type.name().to_string(),
            bit_count: self.bit_count,
            is_master: self.is_master(),
            is_vlsd: self.is_vlsd(),
            has_conversion: self.conversion.is_some() || self.conversion_addr != 0,
            source: self.source.and_then(|i| sources.get(i)).cloned(),
        }
    }

    /// `true` if this is a variable-length (VLSD) channel. One without a link
    /// to its signal data (a recording that was never started) is read as the
    /// field in the record, as `Mdf` does.
    pub fn is_vlsd(&self) -> bool {
        self.channel_type == 1 && self.vlsd_data_address.is_some()
    }

    /// Create a lightweight `ChannelBlock` for the decoder functions (which
    /// only read the record layout): the name and conversion are not cloned.
    /// Build it once per read and reuse it across all records.
    fn to_decode_only_channel_block(&self) -> crate::blocks::channel_block::ChannelBlock {
        Self::build_channel_block(
            self.channel_type,
            self.data_type.clone(),
            self.bit_offset,
            self.byte_offset,
            self.bit_count,
            self.flags,
            self.pos_invalidation_bit,
            None,
            None,
        )
    }

    fn build_channel_block(
        channel_type: u8,
        data_type: DataType,
        bit_offset: u8,
        byte_offset: u32,
        bit_count: u32,
        flags: u32,
        pos_invalidation_bit: u32,
        name: Option<String>,
        conversion: Option<ConversionBlock>,
    ) -> crate::blocks::channel_block::ChannelBlock {
        crate::blocks::channel_block::ChannelBlock {
            header: crate::blocks::common::BlockHeader {
                id: "##CN".to_string(),
                reserved0: 0,
                block_len: 160,
                links_nr: 8,
            },
            next_ch_addr: 0,
            component_addr: 0,
            name_addr: 0,
            source_addr: 0,
            conversion_addr: 0,
            data: 0,
            unit_addr: 0,
            comment_addr: 0,
            channel_type,
            sync_type: 0,
            data_type,
            bit_offset,
            byte_offset,
            bit_count,
            flags,
            pos_invalidation_bit,
            precision: 0,
            reserved1: 0,
            attachment_nr: 0,
            min_raw_value: 0.0,
            max_raw_value: 0.0,
            lower_limit: 0.0,
            upper_limit: 0.0,
            lower_ext_limit: 0.0,
            upper_ext_limit: 0.0,
            attachment_addrs: Vec::new(),
            name,
            conversion,
        }
    }
}

/// Channel group metadata and layout information
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct IndexedChannelGroup {
    /// Group name
    pub name: Option<String>,
    /// Comment
    pub comment: Option<String>,
    /// Position of the group's acquisition source in [`MdfIndex::sources`],
    /// or `None` when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<usize>,
    /// Size of record ID in bytes
    pub record_id_len: u8,
    /// Total size of each record in bytes (excluding record ID and invalidation bytes)
    pub record_size: u32,
    /// Number of invalidation bytes per record
    pub invalidation_bytes: u32,
    /// Number of records in this group
    pub record_count: u64,
    /// Channels in this group
    pub channels: Vec<IndexedChannel>,
    /// Data block locations for this channel group
    pub data_blocks: Vec<DataBlockInfo>,
    /// Index (into [`MdfIndex::channel_groups`]) of the group holding this
    /// group's master channel when it is stored *remotely* — the MDF 4.2
    /// column-oriented layout, where each signal has its own channel group and
    /// points at a shared time group via `cg_cg_master`. `None` when the master
    /// is local (or there is none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_group: Option<usize>,
    /// MDF 4.2 `##LD` storage: [`data_blocks`](Self::data_blocks) are `##DV`
    /// blocks holding only each record's data bytes, and the invalidation
    /// bytes — when the list stores any — are in
    /// [`invalidation_blocks`](Self::invalidation_blocks). An `##LD` without
    /// `##DI` blocks stores no invalidation bytes: every value is valid.
    /// `false` for `##DT` / `##DL` storage (invalidation bytes inline).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub list_data: bool,
    /// The `##DI` blocks of an `##LD` list ([`list_data`](Self::list_data)):
    /// `invalidation_bytes` per record, one stream across the blocks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalidation_blocks: Vec<DataBlockInfo>,
}

impl IndexedChannelGroup {
    /// Invalidation bytes each record actually stores (none for an `##LD`
    /// list without `##DI` blocks).
    pub(crate) fn stored_invalidation_bytes(&self) -> u32 {
        if self.list_data && self.invalidation_blocks.is_empty() {
            0
        } else {
            self.invalidation_bytes
        }
    }

    /// Whether the invalidation bytes are stored apart from the data bytes
    /// (`##LD` with `##DI` blocks).
    pub(crate) fn separate_invalidation(&self) -> bool {
        self.list_data && !self.invalidation_blocks.is_empty() && self.invalidation_bytes > 0
    }

    /// Refuse `##LD` layouts the readers do not support: record ids (an
    /// `##DV` holds none) and `##DI` blocks without data bytes to pair with.
    pub(crate) fn check_list_data(&self) -> Result<(), MdfError> {
        if !self.list_data {
            return Ok(());
        }
        if self.record_id_len != 0 {
            return Err(MdfError::Unsupported(
                "##LD data in a data group with record ids is not supported".to_string(),
            ));
        }
        if !self.invalidation_blocks.is_empty() && self.record_size == 0 {
            return Err(MdfError::Unsupported(
                "##LD with ##DI blocks but no data bytes per record is not supported".to_string(),
            ));
        }
        // ##DI block i holds the invalidation bytes of ##DV block i (reads
        // also check each header against these sizes).
        if self.separate_invalidation() {
            let (data, inval) = (self.data_stream_record_size(), self.invalidation_bytes as u64);
            let records = |b: &DataBlockInfo, size: u64| {
                let len = MdfIndex::data_section_size(b).ok()?;
                (len % size == 0).then_some(len / size)
            };
            let paired = self.data_blocks.len() == self.invalidation_blocks.len()
                && self
                    .data_blocks
                    .iter()
                    .zip(&self.invalidation_blocks)
                    .all(|(v, i)| records(v, data).is_some() && records(v, data) == records(i, inval));
            if !paired {
                return Err(MdfError::InvalidIndex(
                    "##LD ##DV and ##DI blocks do not hold the same records".to_string(),
                ));
            }
        }
        Ok(())
    }

    /// Bytes per record in the [`data_blocks`](Self::data_blocks) stream.
    pub(crate) fn data_stream_record_size(&self) -> u64 {
        let inval = if self.list_data {
            0
        } else {
            self.invalidation_bytes as u64
        };
        self.record_id_len as u64 + self.record_size as u64 + inval
    }

    /// Find a channel in this group by name (first match).
    pub fn channel(&self, name: &str) -> Option<&IndexedChannel> {
        self.channels.iter().find(|c| c.name.as_deref() == Some(name))
    }

    /// Names of every named channel in this group, in record order.
    pub fn channel_names(&self) -> Vec<&str> {
        self.channels.iter().filter_map(|c| c.name.as_deref()).collect()
    }

    /// The group's master channel (channel type 2), if any.
    pub fn master_channel(&self) -> Option<&IndexedChannel> {
        self.channels.iter().find(|c| c.is_master())
    }
}

/// Where an [`MdfIndex`] reads sample data from when asked to.
///
/// The source is *not* serialized with the index — after [`MdfIndex::load`]
/// re-attach one with [`MdfIndex::set_source`]. Building an
/// index never reads sample data; the actual byte-range reads happen lazily on
/// [`MdfIndex::read`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Source {
    /// A local file path, read via memory map.
    File(String),
    /// An HTTP/S3 URL, read via range requests.
    #[cfg(feature = "http")]
    Url(String),
}

impl Source {
    /// The file path or URL as a string.
    pub fn as_str(&self) -> &str {
        match self {
            Source::File(p) => p,
            #[cfg(feature = "http")]
            Source::Url(u) => u,
        }
    }
}

/// A string is a [`Source`]: `http://` / `https://` URLs become
/// [`Source::Url`] (with the `http` feature), anything else a file path.
/// The URL scheme of `value` (`"https"` for `https://…`), if it has one.
/// A Windows drive path (`C:\\…`, `C:/…`) has none.
fn url_scheme(value: &str) -> Option<&str> {
    let (scheme, _) = value.split_once("://")?;
    let mut chars = scheme.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    (valid && scheme.len() > 1).then_some(scheme)
}

/// True for an `http://` / `https://` URL (scheme matched case-insensitively).
fn is_http_url(value: &str) -> bool {
    url_scheme(value).is_some_and(|s| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
}

impl From<&str> for Source {
    fn from(value: &str) -> Self {
        #[cfg(feature = "http")]
        if is_http_url(value) {
            return Source::Url(value.to_string());
        }
        Source::File(value.to_string())
    }
}

impl From<String> for Source {
    fn from(value: String) -> Self {
        Source::from(value.as_str())
    }
}

/// Complete MDF file index
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MdfIndex {
    /// File size for validation
    pub file_size: u64,
    /// Start time of the measurement in nanoseconds since epoch (from MDF header)
    /// None if the start time is not set (0) in the file
    pub start_time_ns: Option<u64>,
    /// Channel groups in the file
    pub channel_groups: Vec<IndexedChannelGroup>,
    /// File attachments (`##AT` blocks), in file order. Indexes saved before
    /// attachments were indexed load with an empty list.
    #[serde(default)]
    pub attachments: Vec<IndexedAttachment>,
    /// Why the attachment chain could not be read to its end, if it could
    /// not: the build keeps going (a corrupt `##AT` chain must not make the
    /// signals unreadable), and `attachments` / `attachment_data` report it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_error: Option<String>,
    /// The file's signal / acquisition sources (`##SI` blocks), each distinct
    /// source once; channels and groups refer to them by position
    /// ([`IndexedChannel::source`], [`IndexedChannelGroup::source`]).
    /// Indexes saved before sources were indexed load with an empty list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<SourceInfo>,
    /// The data source for lazy value reads. Populated by `from_file` /
    /// `from_url`, re-attachable after load via `set_source`. Never
    /// serialized — an index file is portable; the source is environment-local.
    #[serde(skip)]
    pub source: Option<Source>,
    /// The mapping of a file [`source`](Self::source).
    #[cfg(not(target_arch = "wasm32"))]
    #[serde(skip)]
    pub(crate) mapping: crate::mapping::KeptMapping,
}
