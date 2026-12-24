//! Building an index: from a file or bytes in memory, or through a reader
//! that fetches only the metadata.

#[cfg(any(feature = "http", not(target_arch = "wasm32")))]
use super::Source;
use super::{DataBlockInfo, IndexedChannel, IndexedChannelGroup, MdfIndex, RecordLayout};
use crate::api::mdf::Mdf;
use crate::blocks::common::{BlockParse, CopyBudget, check_stored_lengths};
use crate::blocks::dz_block::{DZ_HEADER_LEN, HeaderListBlock};
use crate::blocks::list_data_block::ListDataBlock;
use crate::error::MdfError;
use crate::io::{BorrowedSliceReader, ByteRangeReader};
#[cfg(feature = "http")]
use crate::io::{CachingRangeReader, HttpRangeReader};
use crate::types::SourceInfo;
use std::collections::HashMap;

/// The data blocks of a channel group, as found by the index build.
#[derive(Default)]
struct GroupData {
    data_blocks: Vec<DataBlockInfo>,
    list_data: bool,
    invalidation_blocks: Vec<DataBlockInfo>,
}

impl GroupData {
    fn check_stored_lengths(&self, file_size: u64) -> Result<(), MdfError> {
        check_stored_lengths(
            self.data_blocks.iter().chain(&self.invalidation_blocks).map(|b| b.size),
            file_size,
        )
    }
}

/// The distinct sources met while building an index, and where each `##SI`
/// address landed: every address is read once, and identical sources at
/// different addresses share one entry.
#[derive(Default)]
struct SourceTable {
    sources: Vec<SourceInfo>,
    by_addr: HashMap<u64, Option<usize>>,
    by_value: HashMap<SourceInfo, usize>,
}

impl SourceTable {
    /// Position of the source at `addr` (0 = none), reading it with `read`
    /// the first time the address is seen.
    fn intern(
        &mut self,
        addr: u64,
        read: impl FnOnce() -> Result<Option<SourceInfo>, MdfError>,
    ) -> Result<Option<usize>, MdfError> {
        if addr == 0 {
            return Ok(None);
        }
        if let Some(&position) = self.by_addr.get(&addr) {
            return Ok(position);
        }
        let position = read()?.map(|info| {
            *self.by_value.entry(info.clone()).or_insert_with(|| {
                self.sources.push(info);
                self.sources.len() - 1
            })
        });
        self.by_addr.insert(addr, position);
        Ok(position)
    }
}

impl MdfIndex {
    /// Create an index from an MDF file on disk.
    ///
    /// The file is memory-mapped during the build and must not be modified or
    /// truncated meanwhile (see [`Mdf::from_file`]).
    ///
    /// Not available on `wasm32-unknown-unknown`; use [`from_bytes`](Self::from_bytes) instead.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_file(file_path: &str) -> Result<Self, MdfError> {
        let mdf = Mdf::from_file(file_path)?;
        let file_size = std::fs::metadata(file_path).map_err(MdfError::IOError)?.len();
        let mut index = Self::build_index(mdf, file_size)?;
        index.source = Some(Source::File(file_path.to_string()));
        Ok(index)
    }

    /// Build an index from an MDF file served over HTTP / S3 using range
    /// requests, remembering the URL as the index's [`Source`].
    ///
    /// Only metadata blocks are fetched while building; sample data is read
    /// lazily on [`MdfIndex::read`]. Requires the `http` feature.
    #[cfg(feature = "http")]
    pub fn from_url(url: &str) -> Result<Self, MdfError> {
        Self::from_url_with_chunk_size(url, 1 << 20)
    }

    /// [`MdfIndex::from_url`] with an explicit metadata read-ahead chunk size.
    #[cfg(feature = "http")]
    pub fn from_url_with_chunk_size(url: &str, chunk_size: u64) -> Result<Self, MdfError> {
        let mut http = HttpRangeReader::new(url)?;
        let file_size = http.probe_size()?;
        let mut cached = CachingRangeReader::with_chunk_size(http, chunk_size);
        cached.set_known_size(file_size);
        let mut index = Self::from_range_reader(&mut cached, file_size)?;
        index.source = Some(Source::Url(url.to_string()));
        Ok(index)
    }

    /// Shared index-building logic operating on an already-parsed [`MDF`].
    fn build_index(mdf: Mdf, file_size: u64) -> Result<Self, MdfError> {
        let start_time_ns = mdf.start_time_ns();
        let mut indexed_groups = Vec::new();
        // Resolved conversions to store in the index, and channel texts.
        let mut conversion_budget = CopyBudget::new(file_size);
        let mut text_budget = CopyBudget::new(file_size);
        // (own ##CG address, remote master ##CG address) per group.
        let mut cg_links: Vec<(u64, u64)> = Vec::new();
        let mut sources = SourceTable::default();

        for group in mdf.channel_groups() {
            let raw_cg = group.raw_channel_group();
            cg_links.push((raw_cg.addr, raw_cg.block.master_cg_addr));
            // Unsorted data groups (a record-ID prefix with several channel
            // groups sharing the same data blocks) would make every CG index
            // the same interleaved records as if they were all its own.
            let raw_dg = group.raw_data_group();
            if raw_dg.block.record_id_len > 0 && raw_dg.channel_groups.len() > 1 {
                return Err(MdfError::BlockSerializationError(
                    "unsorted data groups (record IDs with multiple channel groups) \
                     are not supported by the index"
                        .to_string(),
                ));
            }

            let mut indexed_channels = Vec::new();
            let mmap = group.mmap();
            let mut source_at = |addr: u64| sources.intern(addr, || Ok(SourceInfo::lenient(mmap, addr)));

            for channel in group.channels() {
                let block = channel.block();

                // A conversion that cannot be resolved (or no longer fits the
                // budget) is left to the first read, as in a range-reader
                // build: only its address is recorded, and a broken one
                // fails that read rather than the whole build.
                let resolved_conversion = block.conversion.clone().and_then(|mut conversion| {
                    if conversion_budget.is_spent() {
                        return None;
                    }
                    let (result, bytes) = conversion.resolve_counted(mmap, block.conversion_addr);
                    conversion_budget.take(conversion.own_size() + bytes);
                    result.ok().map(|()| conversion)
                });

                let vlsd_data_blocks = if block.channel_type == 1 && block.data != 0 {
                    let mut slice_reader = BorrowedSliceReader { data: mmap };
                    let blocks = Self::extract_vlsd_data_blocks(&mut slice_reader, block.data)?;
                    check_stored_lengths(blocks.iter().map(|b| b.size), file_size)?;
                    blocks
                } else {
                    Vec::new()
                };

                let (name, unit, comment) = (channel.name()?, channel.unit()?, channel.comment()?);
                text_budget.texts([&name, &unit, &comment])?;
                indexed_channels.push(IndexedChannel {
                    name,
                    unit,
                    comment,
                    source: source_at(block.source_addr)?,
                    data_type: block.data_type.clone(),
                    byte_offset: block.byte_offset,
                    bit_offset: block.bit_offset,
                    bit_count: block.bit_count,
                    channel_type: block.channel_type,
                    flags: block.flags,
                    pos_invalidation_bit: block.pos_invalidation_bit,
                    conversion: resolved_conversion,
                    conversion_addr: block.conversion_addr,
                    vlsd_data_address: if block.channel_type == 1 && block.data != 0 {
                        Some(block.data)
                    } else {
                        None
                    },
                    vlsd_data_blocks,
                });
            }

            let data = Self::extract_data_blocks(&group)?;

            indexed_groups.push(IndexedChannelGroup {
                name: group.name()?,
                comment: group.comment()?,
                source: source_at(raw_cg.block.acq_source_addr)?,
                record_id_len: group.raw_data_group().block.record_id_len,
                record_size: group.raw_channel_group().block.samples_byte_nr,
                invalidation_bytes: group.raw_channel_group().block.invalidation_bytes_nr,
                record_count: group.raw_channel_group().block.cycles_nr,
                channels: indexed_channels,
                data_blocks: data.data_blocks,
                master_group: None,
                list_data: data.list_data,
                invalidation_blocks: data.invalidation_blocks,
            });
        }
        for group in &indexed_groups {
            group.check_list_data()?;
        }
        Self::link_remote_masters(&mut indexed_groups, &cg_links);

        let (attachments, attachment_error) = mdf.attachment_entries_lenient();
        Ok(MdfIndex {
            file_size,
            start_time_ns,
            channel_groups: indexed_groups,
            attachments,
            attachment_error: attachment_error.map(|e| e.to_string()),
            sources: sources.sources,
            source: None,
        })
    }

    /// Fill [`IndexedChannelGroup::master_group`] for groups without a local
    /// master whose `##CG` carries an MDF 4.2 remote-master link.
    fn link_remote_masters(groups: &mut [IndexedChannelGroup], cg_links: &[(u64, u64)]) {
        for g in 0..groups.len() {
            let target = cg_links[g].1;
            if target == 0 || groups[g].master_channel().is_some() {
                continue;
            }
            groups[g].master_group = cg_links
                .iter()
                .position(|&(addr, _)| addr == target)
                .filter(|&m| m != g && groups[m].master_channel().is_some());
        }
    }

    /// Extract data block information from a channel group.
    ///
    /// The same bounds-checked, cycle-checked walk as a range-reader build
    /// (over the in-memory file), reading every fragment header: a
    /// truncated file is an error, not a panic.
    fn extract_data_blocks(group: &crate::api::channel_group::ChannelGroup) -> Result<GroupData, MdfError> {
        let mut reader = BorrowedSliceReader { data: group.mmap() };
        let data =
            Self::extract_data_blocks_via_reader(&mut reader, group.raw_data_group().block.data_block_addr, None, 0)?;
        data.check_stored_lengths(group.mmap().len() as u64)?;
        Ok(data)
    }

    /// Create an index from an in-memory MDF byte buffer.
    ///
    /// This is the primary constructor on `wasm32-unknown-unknown`.
    pub fn from_bytes(data: Vec<u8>) -> Result<Self, MdfError> {
        let file_size = data.len() as u64;
        let mdf = Mdf::from_bytes(data)?;
        Self::build_index(mdf, file_size)
    }

    /// Build an [`MdfIndex`] using only [`ByteRangeReader`] calls.
    ///
    /// Issues range reads for the file's metadata structures (identification,
    /// header, data groups, channel groups, channels, text and conversion
    /// blocks, and data-block headers) but never reads the sample data
    /// itself. Intended for remote sources such as HTTP-served files; wrap
    /// the underlying reader in [`CachingRangeReader`] to keep the number of
    /// underlying requests low.
    ///
    /// `file_size` is stored on the resulting index for use by later byte-range
    /// calculations. Callers should obtain it from a HEAD request (e.g.
    /// [`HttpRangeReader::probe_size`]) or other out-of-band metadata.
    pub fn from_range_reader<R>(reader: &mut R, file_size: u64) -> Result<Self, MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        use crate::parsing::reader_walk;

        let walk = reader_walk::walk(reader, file_size)?;

        let start_time_ns = if walk.header.abs_time == 0 {
            None
        } else {
            Some(walk.header.abs_time)
        };

        let mut indexed_groups = Vec::with_capacity(walk.groups.len());
        let mut sources = SourceTable::default();
        let cg_links: Vec<(u64, u64)> = walk.groups.iter().map(|g| (g.cg_addr, g.cg.master_cg_addr)).collect();
        for group in walk.groups {
            let mut indexed_channels = Vec::with_capacity(group.channels.len());
            for ch in group.channels {
                let block = ch.block;
                let source = sources.intern(block.source_addr, || {
                    SourceInfo::via_reader(reader, block.source_addr, file_size)
                })?;
                let vlsd_data_blocks = if block.channel_type == 1 && block.data != 0 {
                    let blocks = Self::extract_vlsd_data_blocks(reader, block.data)?;
                    check_stored_lengths(blocks.iter().map(|b| b.size), file_size)?;
                    blocks
                } else {
                    Vec::new()
                };
                indexed_channels.push(IndexedChannel {
                    name: ch.name,
                    unit: ch.unit,
                    comment: ch.comment,
                    source,
                    data_type: block.data_type.clone(),
                    byte_offset: block.byte_offset,
                    bit_offset: block.bit_offset,
                    bit_count: block.bit_count,
                    channel_type: block.channel_type,
                    flags: block.flags,
                    pos_invalidation_bit: block.pos_invalidation_bit,
                    // Remote / range-reader builds defer conversion resolution:
                    // only the block's location is recorded here; it is fetched
                    // and resolved lazily on the first value read.
                    conversion: None,
                    conversion_addr: ch.conversion_addr,
                    vlsd_data_address: if block.channel_type == 1 && block.data != 0 {
                        Some(block.data)
                    } else {
                        None
                    },
                    vlsd_data_blocks,
                });
            }

            // The group's record layout, so equal-length ##DL / ##LD lists
            // can be sized without touching the data region.
            let layout = RecordLayout {
                records: group.cg.cycles_nr,
                data_bytes: group.record_id_len as u64 + group.cg.samples_byte_nr as u64,
                invalidation_bytes: group.cg.invalidation_bytes_nr as u64,
            };
            let data = Self::extract_data_blocks_via_reader(reader, group.data_block_addr, Some(layout), file_size)?;
            data.check_stored_lengths(file_size)?;

            let acq_source = group.cg.acq_source_addr;
            let source = sources.intern(acq_source, || SourceInfo::via_reader(reader, acq_source, file_size))?;
            indexed_groups.push(IndexedChannelGroup {
                name: group.cg_name,
                comment: group.cg_comment,
                source,
                record_id_len: group.record_id_len,
                record_size: group.cg.samples_byte_nr,
                invalidation_bytes: group.cg.invalidation_bytes_nr,
                record_count: group.cg.cycles_nr,
                channels: indexed_channels,
                data_blocks: data.data_blocks,
                master_group: None,
                list_data: data.list_data,
                invalidation_blocks: data.invalidation_blocks,
            });
        }
        for group in &indexed_groups {
            group.check_list_data()?;
        }
        Self::link_remote_masters(&mut indexed_groups, &cg_links);

        let (attachments, attachment_error) =
            crate::attachment::walk_lenient(reader, walk.header.first_attachment_addr, file_size);
        // A failed read is not a property of the file: fail the build (a
        // retry may succeed) instead of recording it in the index.
        if let Some(MdfError::IOError(e)) = attachment_error {
            return Err(MdfError::IOError(e));
        }
        Ok(MdfIndex {
            file_size,
            start_time_ns,
            channel_groups: indexed_groups,
            attachments,
            attachment_error: attachment_error.map(|e| e.to_string()),
            sources: sources.sources,
            source: None,
        })
    }

    /// Mirror of [`Self::extract_data_blocks`] that fetches headers via a
    /// [`ByteRangeReader`] instead of slicing into a memory map.
    ///
    /// When `reader.is_probing()` (an incremental gap-discovery pass — see
    /// [`ByteRangeReader::is_probing`]), a failed read stops walking this
    /// group's data-block chain and returns what was collected so far instead
    /// of propagating the error: the reader has already recorded the miss, so
    /// the caller can fetch it and retry. The resulting index is **partial**
    /// and must be discarded while any reader miss remains — this is exactly
    /// the batched gap-discovery contract `MdfIndex::from_range_reader`
    /// callers (`buildIndexStep`/`IndexBuilder::step`) already enforce by only
    /// reporting `done` once a pass records zero misses. On-demand readers
    /// (the default `is_probing() == false`) are unaffected: a failed read is
    /// still fatal, exactly as before.
    ///
    /// For an **equal-length** `##DL` list (`dl_flags` bit 0) reached directly
    /// from the data group, the fragment sizes follow from the list itself:
    /// every fragment but the last holds `dl_equal_length` bytes and the last
    /// holds the rest of `expected_bytes` (cycle count × record size). When
    /// that arithmetic is consistent with the number of fragments and the file
    /// size, the fragment headers are **not read** — on a column-oriented file
    /// whose metadata sits at the front this keeps the whole index build inside
    /// the metadata prefix (one or two requests, independent of the number of
    /// data blocks). Reads still verify each fragment header they fetch. Any
    /// inconsistency falls back to reading the headers.
    fn extract_data_blocks_via_reader<R>(
        reader: &mut R,
        data_block_addr: u64,
        layout: Option<RecordLayout>,
        file_size: u64,
    ) -> Result<GroupData, MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        let mut out = GroupData::default();

        // Read a range, but when probing and the read fails, stop walking
        // this chain and hand back what's been collected so far rather than
        // aborting the whole build.
        macro_rules! probe_read {
            ($offset:expr, $len:expr) => {
                match reader.read_range($offset, $len) {
                    Ok(b) => b,
                    Err(e) => {
                        if reader.is_probing() {
                            return Ok(out);
                        }
                        return Err(e);
                    }
                }
            };
        }

        let mut current_block_address = data_block_addr;
        let mut visited = std::collections::HashSet::new();

        while current_block_address != 0 {
            if !visited.insert(current_block_address) {
                return Err(MdfError::BlockLinkError(format!(
                    "cycle detected in data block chain at address {:#x}",
                    current_block_address
                )));
            }
            let header_bytes = probe_read!(current_block_address, 24);
            let block_header = crate::blocks::common::BlockHeader::from_bytes(&header_bytes)?;
            // An ##LD chain continues with ##LD blocks only (as `Mdf` requires).
            if out.list_data && block_header.id != "##LD" {
                return Err(MdfError::BlockSerializationError(format!(
                    "##LD chained to a {} block",
                    block_header.id
                )));
            }

            match block_header.id.as_str() {
                "##DT" | "##DV" => {
                    out.data_blocks
                        .push(DataBlockInfo::plain(current_block_address, block_header.block_len));
                    current_block_address = 0;
                }
                "##DZ" => {
                    let dz = probe_read!(current_block_address, DZ_HEADER_LEN);
                    out.data_blocks.push(DataBlockInfo::from_header(
                        current_block_address,
                        &block_header,
                        Some(&dz),
                        &["##DT", "##DV"],
                    )?);
                    current_block_address = 0;
                }
                "##HL" => {
                    // Header of a list of compressed blocks: continue with
                    // its first ##DL (whose fragments are then read, never
                    // derived: they are compressed).
                    let hl_bytes = probe_read!(current_block_address, block_header.block_len);
                    current_block_address = HeaderListBlock::from_bytes(&hl_bytes)?.first_dl;
                }
                "##DL" => {
                    let dl_bytes = probe_read!(current_block_address, block_header.block_len);
                    let data_list_block = crate::blocks::data_list_block::DataListBlock::from_bytes(&dl_bytes)?;

                    if current_block_address == data_block_addr
                        && data_list_block.next == 0
                        && let Some(derived) = Self::derive_equal_length_fragments(
                            &data_list_block,
                            layout.and_then(|l| l.records.checked_mul(l.data_bytes + l.invalidation_bytes)),
                            file_size,
                        )
                    {
                        out.data_blocks.extend(derived);
                        break;
                    }

                    for &fragment_address in &data_list_block.data_links {
                        if fragment_address == 0 {
                            continue; // NIL link (skipped by the in-memory reader too)
                        }
                        let frag_header_bytes = probe_read!(fragment_address, 24);
                        let fragment_header = crate::blocks::common::BlockHeader::from_bytes(&frag_header_bytes)?;
                        let dz = match fragment_header.id.as_str() {
                            "##DZ" => Some(probe_read!(fragment_address, DZ_HEADER_LEN)),
                            "##DT" | "##DV" => None,
                            other => {
                                return Err(MdfError::BlockIDError {
                                    actual: other.to_string(),
                                    expected: "##DT / ##DV / ##DZ".to_string(),
                                });
                            }
                        };
                        out.data_blocks.push(DataBlockInfo::from_header(
                            fragment_address,
                            &fragment_header,
                            dz.as_deref(),
                            &["##DT", "##DV"],
                        )?);
                    }

                    current_block_address = data_list_block.next;
                }
                "##LD" => {
                    // Like `Mdf`: an ##LD must be the data group's first data
                    // block or follow another ##LD.
                    if !out.list_data && current_block_address != data_block_addr {
                        return Err(MdfError::BlockSerializationError(
                            "##LD chained after another data block type".to_string(),
                        ));
                    }
                    let ld_bytes = probe_read!(current_block_address, block_header.block_len);
                    let list = ListDataBlock::from_bytes(&ld_bytes)?;
                    if out.list_data
                        && !out.data_blocks.is_empty()
                        && list.has_invalidation() != !out.invalidation_blocks.is_empty()
                    {
                        return Err(MdfError::BlockSerializationError(
                            "##LD chain mixes lists with and without ##DI blocks".to_string(),
                        ));
                    }
                    out.list_data = true;
                    if list.invalidation_links.contains(&0) || list.data_links.contains(&0) {
                        return Err(MdfError::BlockSerializationError(
                            "##LD with a NIL data or ##DI link is not supported".to_string(),
                        ));
                    }
                    if current_block_address == data_block_addr
                        && list.next == 0
                        && let Some((dv, di)) = Self::derive_list_data_fragments(&list, layout, file_size)
                    {
                        out.data_blocks.extend(dv);
                        out.invalidation_blocks.extend(di);
                        break;
                    }
                    for (i, links) in [&list.data_links, &list.invalidation_links].into_iter().enumerate() {
                        for &addr in links {
                            let header = probe_read!(addr, 24);
                            let header = crate::blocks::common::BlockHeader::from_bytes(&header)?;
                            let expected = if i == 0 { "##DV" } else { "##DI" };
                            if header.id != expected && header.id != "##DZ" {
                                return Err(MdfError::BlockIDError {
                                    actual: header.id,
                                    expected: expected.to_string(),
                                });
                            }
                            let dz = if header.id == "##DZ" {
                                Some(probe_read!(addr, DZ_HEADER_LEN))
                            } else {
                                None
                            };
                            let block = DataBlockInfo::from_header(addr, &header, dz.as_deref(), &[expected])?;
                            if i == 0 {
                                out.data_blocks.push(block)
                            } else {
                                out.invalidation_blocks.push(block)
                            }
                        }
                    }
                    current_block_address = list.next;
                }
                unexpected_id => {
                    return Err(MdfError::BlockIDError {
                        actual: unexpected_id.to_string(),
                        expected: "##DT / ##DV / ##DL / ##HL / ##LD / ##DZ".to_string(),
                    });
                }
            }
        }

        Ok(out)
    }

    /// Fragment locations of an equal-length `##DL` derived without reading
    /// the fragments (see [`Self::extract_data_blocks_via_reader`]); `None`
    /// when the list is not equal-length or the numbers do not add up.
    fn derive_equal_length_fragments(
        dl: &crate::blocks::data_list_block::DataListBlock,
        expected_bytes: Option<u64>,
        file_size: u64,
    ) -> Option<Vec<DataBlockInfo>> {
        let equal = dl.data_block_len.filter(|_| dl.flags & 1 != 0)?;
        Self::derive_fragments(&dl.data_links, equal, expected_bytes?, file_size)
    }

    /// `##DV` and `##DI` locations of an equal-sample-count `##LD` derived
    /// from the record layout without reading the blocks (as for an
    /// equal-length `##DL`); `None` when anything does not add up.
    fn derive_list_data_fragments(
        list: &ListDataBlock,
        layout: Option<RecordLayout>,
        file_size: u64,
    ) -> Option<(Vec<DataBlockInfo>, Vec<DataBlockInfo>)> {
        let layout = layout?;
        let samples = list.equal_sample_count?;
        let dv = Self::derive_fragments(
            &list.data_links,
            samples.checked_mul(layout.data_bytes)?,
            layout.records.checked_mul(layout.data_bytes)?,
            file_size,
        )?;
        let di = if list.has_invalidation() {
            Self::derive_fragments(
                &list.invalidation_links,
                samples.checked_mul(layout.invalidation_bytes)?,
                layout.records.checked_mul(layout.invalidation_bytes)?,
                file_size,
            )?
        } else {
            Vec::new()
        };
        Some((dv, di))
    }

    /// Blocks at `links` holding `equal` data bytes each but the last, which
    /// holds the rest of `total`; `None` unless that is consistent (and every
    /// block lies in the file, in ascending order without overlap).
    fn derive_fragments(links: &[u64], equal: u64, total: u64, file_size: u64) -> Option<Vec<DataBlockInfo>> {
        let n = links.len() as u64;
        if equal == 0 || n == 0 || total == 0 || links.contains(&0) {
            return None;
        }
        // (n-1) full fragments plus a non-empty last one must hold exactly `total`.
        let full = (n - 1).checked_mul(equal)?;
        if total <= full || total > full.checked_add(equal)? {
            return None;
        }
        let last = total - full;
        let mut out: Vec<DataBlockInfo> = Vec::with_capacity(n as usize);
        for (i, &addr) in links.iter().enumerate() {
            let data = if i as u64 + 1 == n { last } else { equal };
            let size = data.checked_add(24)?;
            if file_size > 0 && addr.checked_add(size)? > file_size {
                return None;
            }
            // Fragments must not overlap (ascending, each starting after the
            // previous one ends); anything else is left to the headers.
            if let Some(prev) = out.last()
                && addr < prev.file_offset.checked_add(prev.size)?
            {
                return None;
            }
            out.push(DataBlockInfo::plain(addr, size));
        }
        Some(out)
    }

    /// Walk a VLSD channel's `data` chain (a single `##SD`, or a `##DL` chain
    /// of `##SD`/`##DZ` fragments) and record each fragment's location in chain
    /// order.
    ///
    /// Generic over [`ByteRangeReader`] so the mmap path (via
    /// [`BorrowedSliceReader`]) and the remote path share one implementation.
    /// Cycle-detects the `##DL` `next` chain, rejects unexpected block IDs, and
    /// validates that a variable-length `##DL`'s per-fragment virtual offsets
    /// reproduce the running sum of prior fragments' data-section sizes — the
    /// invariant the offset-based reader relies on.
    ///
    /// When `reader.is_probing()`, a failed read stops walking this VLSD
    /// chain and returns what was collected so far instead of propagating the
    /// error — see the identical rationale on
    /// [`Self::extract_data_blocks_via_reader`]. Non-probing readers keep
    /// today's fatal-on-first-miss behavior.
    fn extract_vlsd_data_blocks<R>(reader: &mut R, data_addr: u64) -> Result<Vec<DataBlockInfo>, MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        let mut data_blocks: Vec<DataBlockInfo> = Vec::new();

        // See `extract_data_blocks_via_reader`'s `probe_read!` for the
        // rationale: batched gap discovery skips an unreadable subtree
        // instead of aborting the whole pass, but only when probing.
        macro_rules! probe_read {
            ($offset:expr, $len:expr) => {
                match reader.read_range($offset, $len) {
                    Ok(b) => b,
                    Err(e) => {
                        if reader.is_probing() {
                            return Ok(data_blocks);
                        }
                        return Err(e);
                    }
                }
            };
        }

        let mut visited: std::collections::HashSet<u64> = std::collections::HashSet::new();
        // Running sum of fragment data-section sizes (size - 24), i.e. the
        // virtual start offset of the next fragment in the concatenated stream.
        let mut running_offset: u64 = 0;
        let mut current = data_addr;

        while current != 0 {
            let header_bytes = probe_read!(current, 24);
            let header = crate::blocks::common::BlockHeader::from_bytes(&header_bytes)?;

            match header.id.as_str() {
                "##SD" => {
                    data_blocks.push(DataBlockInfo::plain(current, header.block_len));
                    current = 0;
                }
                "##DZ" => {
                    let dz = probe_read!(current, DZ_HEADER_LEN);
                    data_blocks.push(DataBlockInfo::from_header(current, &header, Some(&dz), &["##SD"])?);
                    current = 0;
                }
                "##HL" => {
                    if !visited.insert(current) {
                        return Err(MdfError::BlockLinkError(format!(
                            "cycle detected in VLSD data list chain at address {:#x}",
                            current
                        )));
                    }
                    let hl_bytes = probe_read!(current, header.block_len);
                    current = HeaderListBlock::from_bytes(&hl_bytes)?.first_dl;
                }
                "##DL" => {
                    // Cycle detection on the DL chain: a chain revisiting an
                    // address would otherwise loop forever.
                    if !visited.insert(current) {
                        return Err(MdfError::BlockLinkError(format!(
                            "cycle detected in VLSD data list chain at address {:#x}",
                            current
                        )));
                    }
                    let dl_bytes = probe_read!(current, header.block_len);
                    let dl = crate::blocks::data_list_block::DataListBlock::from_bytes(&dl_bytes)?;

                    for (i, &fragment_address) in dl.data_links.iter().enumerate() {
                        if fragment_address == 0 {
                            continue;
                        }
                        let frag_header_bytes = probe_read!(fragment_address, 24);
                        let frag_header = crate::blocks::common::BlockHeader::from_bytes(&frag_header_bytes)?;
                        let dz = match frag_header.id.as_str() {
                            "##SD" => None,
                            "##DZ" => Some(probe_read!(fragment_address, DZ_HEADER_LEN)),
                            other => {
                                return Err(MdfError::BlockIDError {
                                    actual: other.to_string(),
                                    expected: "##SD / ##DZ".to_string(),
                                });
                            }
                        };

                        // A variable-length DL carries an explicit virtual
                        // offset per fragment. The offset-based read path maps
                        // an inline offset to a fragment via cumulative
                        // data-section sizes, so a non-contiguous chain would
                        // silently mislocate entries — reject it here.
                        if let Some(offsets) = &dl.offsets
                            && let Some(&declared) = offsets.get(i)
                            && declared != running_offset
                        {
                            return Err(MdfError::BlockSerializationError(format!(
                                "non-contiguous VLSD ##SD chain is unsupported: \
                                         fragment at offset {} declares virtual start {} \
                                         but the running data-section sum is {}",
                                fragment_address, declared, running_offset
                            )));
                        }

                        let block =
                            DataBlockInfo::from_header(fragment_address, &frag_header, dz.as_deref(), &["##SD"])?;
                        let data_section = match block.uncompressed_size {
                            Some(size) => Some(size),
                            None => frag_header.block_len.checked_sub(24),
                        }
                        .ok_or_else(|| {
                            MdfError::BlockSerializationError(format!(
                                "VLSD fragment at offset {} has size {} \
                                 (smaller than the 24-byte block header)",
                                fragment_address, frag_header.block_len
                            ))
                        })?;
                        running_offset = running_offset.checked_add(data_section).ok_or_else(|| {
                            MdfError::BlockSerializationError(
                                "VLSD ##SD chain total size overflows the address space".to_string(),
                            )
                        })?;

                        data_blocks.push(block);
                    }

                    current = dl.next;
                }
                other => {
                    return Err(MdfError::BlockIDError {
                        actual: other.to_string(),
                        expected: "##SD / ##DL / ##HL / ##DZ".to_string(),
                    });
                }
            }
        }

        Ok(data_blocks)
    }
}
