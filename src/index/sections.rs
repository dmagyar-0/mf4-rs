//! Reading a group's data blocks as one stream of records: which bytes to
//! fetch, inflating, joining.

use super::{DataBlockInfo, IndexedChannelGroup, MdfIndex};
use crate::blocks::common::{BlockHeader, BlockParse};
use crate::blocks::dz_block::{DzBlock, InflatedAhead};
use crate::error::MdfError;
use crate::io::ByteRangeReader;
use crate::parsing::record_stream::{RecordCarry, confirms_records};

/// Largest single read issued when coalescing adjacent data blocks (64 MiB).
pub(super) const MAX_COALESCED_READ: u64 = 64 * 1024 * 1024;

/// What a read verifies in each data block header.
#[derive(Clone, Copy)]
pub(super) struct BlockCheck {
    /// Required block id (`None`: `##DT` or `##DV`).
    id: Option<&'static str>,
    /// The header's length must equal the indexed size (the `##DV` and
    /// `##DI` streams of an `##LD` list must line up block for block).
    exact: bool,
}

impl BlockCheck {
    pub(super) const ANY: Self = BlockCheck { id: None, exact: false };
    const DV_EXACT: Self = BlockCheck {
        id: Some("##DV"),
        exact: true,
    };
    const DI_EXACT: Self = BlockCheck {
        id: Some("##DI"),
        exact: true,
    };

    pub(super) const SD: Self = BlockCheck {
        id: Some("##SD"),
        exact: true,
    };

    /// The check for a group's `data_blocks` read on their own: an `##LD`
    /// list holds only `##DV` blocks.
    fn data(group: &IndexedChannelGroup) -> Self {
        if group.list_data {
            BlockCheck {
                id: Some("##DV"),
                exact: false,
            }
        } else {
            Self::ANY
        }
    }
}

impl MdfIndex {
    /// Read the data sections of `blocks` in order, coalescing blocks that sit
    /// back to back in the file (at most 7 bytes of alignment padding apart)
    /// into a single read of up to [`MAX_COALESCED_READ`] bytes, and call `f`
    /// with each block's data section.
    ///
    /// A column-oriented file stores each signal's blocks contiguously, so a
    /// whole signal arrives in one range request instead of one per block.
    /// Every read starts at a block header, and each block's header is
    /// verified (`##DT`/`##DV`) before its data is decoded. The header's own
    /// length is authoritative: when it disagrees with the indexed size (e.g.
    /// fragment sizes derived from an equal-length `##DL` and a stale cycle
    /// count), the block's real data section is used — re-read if it extends
    /// beyond the coalesced read — so bytes beyond a block are never decoded.
    /// `check` can pin the block id and, with `exact`, refuse a header whose
    /// length differs from the indexed size.
    pub(super) fn for_each_data_section<R, F>(
        reader: &mut R,
        blocks: &[DataBlockInfo],
        check: BlockCheck,
        mut f: F,
    ) -> Result<(), MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
        F: FnMut(&[u8]) -> Result<(), MdfError>,
    {
        // With a probing reader every missing section is recorded in one
        // pass (sections after a miss are requested but not decoded), so a
        // batched read needs one round, not one per section.
        let mut first_err = None;
        let mut i = 0;
        while i < blocks.len() {
            let start = blocks[i].file_offset;
            Self::data_section_size(&blocks[i])?;
            let mut end = start
                .checked_add(blocks[i].size)
                .ok_or_else(|| MdfError::InvalidIndex("data block offset overflows".to_string()))?;
            let mut j = i + 1;
            while j < blocks.len() {
                let b = &blocks[j];
                let b_end = b.file_offset.saturating_add(b.size);
                if b.file_offset < end || b.file_offset - end > 7 || b.size < 24 || b_end - start > MAX_COALESCED_READ {
                    break;
                }
                end = b_end;
                j += 1;
            }
            let buf = match reader.read_range_cow(start, end - start) {
                Ok(buf) if first_err.is_none() => buf,
                Ok(_) => {
                    i = j;
                    continue;
                }
                Err(e) => {
                    if !reader.is_probing() {
                        return Err(e);
                    }
                    first_err.get_or_insert(e);
                    i = j;
                    continue;
                }
            };
            // A block longer than the index says, to be read on its own.
            let mut longer = None;
            let mut inflated = InflatedAhead::new();
            for (k, b) in blocks[i..j].iter().enumerate() {
                let header_start = (b.file_offset - start) as usize;
                let data_start = header_start + 24;
                let header = buf.get(header_start..data_start);
                if Self::is_dz_header(header) {
                    let len = BlockHeader::from_bytes(header.unwrap_or(&[]))?.block_len;
                    let Some(raw) = usize::try_from(len)
                        .ok()
                        .and_then(|l| buf.get(header_start..)?.get(..l))
                    else {
                        longer = Some((i + k, true, b.file_offset, len));
                        break;
                    };
                    let data = Self::parse_compressed(raw, check).and_then(|dz| {
                        inflated.next(&dz, || {
                            blocks[i + k + 1..j].iter().map_while(|b| {
                                let raw = buf.get((b.file_offset - start) as usize..)?;
                                Self::is_dz_header(raw.get(..24)).then_some(raw)?;
                                Self::parse_compressed(raw, check).ok()
                            })
                        })
                    });
                    f(&Self::check_inflated(data, b, check)?)?;
                    continue;
                }
                let len = Self::verified_data_len(header, b, check.id)?;
                if check.exact && len != Self::data_section_size(b)? {
                    return Err(MdfError::InvalidIndex(format!(
                        "data block at offset {} holds {} data bytes but the index expects {} \
                         (inconsistent file; rebuild the index)",
                        b.file_offset,
                        len,
                        Self::data_section_size(b)?
                    )));
                }
                let data = usize::try_from(len)
                    .ok()
                    .and_then(|l| buf.get(data_start..data_start.checked_add(l)?));
                let Some(data) = data else {
                    longer = Some((i + k, false, b.file_offset + 24, len));
                    break;
                };
                f(data)?;
            }
            if let Some((k, compressed, from, len)) = longer {
                drop(buf);
                let bytes = reader.read_range_cow(from, len)?;
                match compressed {
                    true => f(&Self::inflate_block(&bytes, &blocks[k], check)?)?,
                    false => f(&bytes)?,
                }
                i = k + 1;
                continue;
            }
            i = j;
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Check that `header` (the 24 header bytes of `block`, if available) is an
    /// uncompressed `##DT`/`##DV` block — or exactly the `expected` id — and
    /// return the length of its data section according to the header (which
    /// wins over the indexed size).
    fn verified_data_len(
        header: Option<&[u8]>,
        block: &DataBlockInfo,
        expected: Option<&str>,
    ) -> Result<u64, MdfError> {
        let h = BlockHeader::from_bytes(header.unwrap_or(&[]))?;
        let id_ok = match expected {
            Some(id) => h.id == id,
            None => h.id == "##DT" || h.id == "##DV",
        };
        if id_ok && h.block_len >= 24 {
            return Ok(h.block_len - 24);
        }
        Err(MdfError::InvalidIndex(format!(
            "data block at offset {} is {} with length {} but the index expects an \
             uncompressed {} block of {} bytes (compressed or inconsistent \
             file; rebuild the index)",
            block.file_offset,
            h.id,
            h.block_len,
            expected.unwrap_or("##DT/##DV"),
            block.size
        )))
    }

    /// Size of a decoded record (record id + data + stored invalidation
    /// bytes) for a group, validated non-zero so callers can safely divide by
    /// it. For `##LD` storage with `##DI` blocks this is the record joined
    /// from both streams (see [`Self::for_each_whole_records`]).
    pub(super) fn checked_record_size(group: &IndexedChannelGroup) -> Result<usize, MdfError> {
        let size =
            group.record_id_len as usize + group.record_size as usize + group.stored_invalidation_bytes() as usize;
        if size == 0 {
            return Err(MdfError::Unsupported(format!(
                "the records of channel group '{}' have no stored bytes",
                group.name.as_deref().unwrap_or("<unnamed>")
            )));
        }
        Ok(size)
    }

    /// Size of a data block's data section (block size minus the 24-byte
    /// header), validated so a corrupt/forged block size cannot underflow.
    pub(super) fn data_section_size(data_block: &DataBlockInfo) -> Result<u64, MdfError> {
        if data_block.is_compressed {
            return data_block.uncompressed_size.ok_or_else(|| {
                MdfError::InvalidIndex(format!(
                    "the index does not record the inflated size of the compressed block at \
                     offset {} (built by an older version); rebuild the index",
                    data_block.file_offset
                ))
            });
        }
        data_block.size.checked_sub(24).ok_or_else(|| {
            MdfError::InvalidIndex(format!(
                "data block at offset {} has size {} \
                 (smaller than the 24-byte block header)",
                data_block.file_offset, data_block.size
            ))
        })
    }

    /// The data section of the compressed block `block`, inflated from its
    /// bytes `raw` (at least its whole block).
    pub(super) fn inflate_block(
        raw: &[u8],
        block: &DataBlockInfo,
        check: BlockCheck,
    ) -> Result<std::sync::Arc<[u8]>, MdfError> {
        let data = Self::parse_compressed(raw, check).and_then(|dz| dz.decompress_shared());
        Self::check_inflated(data, block, check)
    }

    /// The `##DZ` block at the start of `raw`, if it replaces one of the
    /// block types `check` accepts.
    fn parse_compressed(raw: &[u8], check: BlockCheck) -> Result<DzBlock<'_>, MdfError> {
        let dz = DzBlock::from_bytes(raw)?;
        dz.info().expect_org(Self::check_ids(check))?;
        Ok(dz)
    }

    /// `data`, inflated from `block`. A block indexed as compressed must
    /// inflate to the size it declared at build time. One indexed as
    /// uncompressed (a fragment of an equal-length list, sized without
    /// reading its header) is held to the derived size only where
    /// uncompressed blocks are (`exact`); otherwise its own size wins, as for
    /// a header whose length differs from the list's.
    fn check_inflated(
        data: Result<std::sync::Arc<[u8]>, MdfError>,
        block: &DataBlockInfo,
        check: BlockCheck,
    ) -> Result<std::sync::Arc<[u8]>, MdfError> {
        let data =
            data.map_err(|e| e.within(format_args!("compressed data block at offset {:#x}", block.file_offset)))?;
        if (check.exact || block.is_compressed) && data.len() as u64 != Self::data_section_size(block)? {
            return Err(MdfError::InvalidIndex(format!(
                "compressed data block at offset {} inflates to {} bytes but the index expects {} \
                 (inconsistent file; rebuild the index)",
                block.file_offset,
                data.len(),
                Self::data_section_size(block)?
            )));
        }
        Ok(data)
    }

    /// The block ids a data read accepts under `check`.
    fn check_ids(check: BlockCheck) -> &'static [&'static str] {
        match check.id {
            Some("##DV") => &["##DV"],
            Some("##DI") => &["##DI"],
            Some("##SD") => &["##SD"],
            _ => &["##DT", "##DV"],
        }
    }

    /// `true` when `header` (a block's first 24 bytes) is a `##DZ` header.
    fn is_dz_header(header: Option<&[u8]>) -> bool {
        header.is_some_and(|h| h.starts_with(b"##DZ"))
    }

    /// Call `f` with the records `[start, start + count)` of the stream formed
    /// by `blocks` (each call a run of whole records).
    ///
    /// The blocks form one byte stream, in which record `i` occupies bytes
    /// `[i·size, (i+1)·size)`: only the part of each block the window covers
    /// is read, and a record split between two blocks is reassembled. Blocks
    /// stored back to back (≤ 7 bytes of padding apart) whose window parts
    /// join up are fetched in one request of up to [`MAX_COALESCED_READ`]
    /// bytes, so a window over a contiguous signal costs one request (two
    /// when it starts inside a block: its header, then the data). Every
    /// block header is verified; `expected` additionally pins the block id
    /// and `exact` requires the header's length to equal the indexed size
    /// (for `##LD` streams, whose `##DV` and `##DI` blocks must line up).
    fn for_each_window_section<R, F>(
        reader: &mut R,
        blocks: &[DataBlockInfo],
        record_size: usize,
        start: u64,
        count: u64,
        check: BlockCheck,
        mut f: F,
    ) -> Result<(), MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
        F: FnMut(&[u8]) -> Result<(), MdfError>,
    {
        let size = record_size as u64;
        let overflow = || MdfError::InvalidArgument("record window overflows".to_string());
        let window_start = start.checked_mul(size).ok_or_else(overflow)?;
        let window_end = start
            .checked_add(count)
            .and_then(|e| e.checked_mul(size))
            .ok_or_else(overflow)?;
        // The part of each block the window covers: (block, offset in its data, length).
        let mut pieces: Vec<(&DataBlockInfo, u64, u64)> = Vec::new();
        // Stream offset of the current block's first data byte.
        let mut block_start = 0u64;
        for block in blocks {
            if block_start >= window_end {
                break;
            }
            let block_end = block_start.saturating_add(Self::data_section_size(block)?);
            let (from, to) = (window_start.max(block_start), window_end.min(block_end));
            if from < to {
                // Offsets below stay inside `[file_offset, file_offset + size]`,
                // so this one check rules out overflow for a forged index.
                if block.file_offset.checked_add(block.size).is_none() {
                    return Err(MdfError::InvalidIndex(format!(
                        "data block at offset {} with size {} overflows the file address space",
                        block.file_offset, block.size
                    )));
                }
                pieces.push((block, from - block_start, to - from));
            }
            block_start = block_end;
        }

        let mut records = RecordCarry::new(record_size);
        // A probing reader (the wasm fragment driver) records every missing
        // range of the window in one pass instead of stopping at the first.
        let mut first_err = None;
        let mut i = 0;
        while i < pieces.len() {
            let (first, first_rel, first_len) = pieces[i];
            if first.is_compressed {
                // A compressed block is read and inflated whole; the window
                // takes its part of the original data.
                match reader.read_range_cow(first.file_offset, first.size) {
                    Ok(raw) if first_err.is_none() => {
                        let data = Self::inflate_block(&raw, first, check)?;
                        let (from, to) = (first_rel as usize, (first_rel + first_len) as usize);
                        records.feed(&data[from..to], &mut f)?;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        if !reader.is_probing() {
                            return Err(e);
                        }
                        first_err.get_or_insert(e);
                    }
                }
                i += 1;
                continue;
            }
            // Extend the group while the next block starts right after this
            // one and the window covers this one to its end.
            let mut j = i + 1;
            while j < pieces.len() {
                let (prev, prev_rel, prev_len) = pieces[j - 1];
                let (next, next_rel, next_len) = pieces[j];
                let prev_end = prev.file_offset.saturating_add(prev.size);
                let span_end = next.file_offset.saturating_add(24 + next_len);
                if next.is_compressed
                    || prev_rel + prev_len != prev.size.saturating_sub(24)
                    || next_rel != 0
                    || next.file_offset < prev_end
                    || next.file_offset - prev_end > 7
                    || span_end.saturating_sub(first.file_offset) > MAX_COALESCED_READ
                {
                    break;
                }
                j += 1;
            }
            let (last, last_rel, last_len) = pieces[j - 1];
            let end = last.file_offset + 24 + last_rel + last_len;
            // One read from the first block's header (or, for a window that
            // starts inside it, from its first wanted byte plus a separate
            // header read).
            let base = if first_rel == 0 {
                first.file_offset
            } else {
                first.file_offset + 24 + first_rel
            };
            // Both reads are attempted even when the first fails, so a probing
            // reader records both gaps in one pass.
            let header = if first_rel == 0 {
                Ok(None)
            } else {
                reader.read_range(first.file_offset, 24).map(Some)
            };
            let probing = reader.is_probing();
            let data = reader.read_range_cow(base, end - base);
            // A block indexed as uncompressed (a derived fragment) but stored
            // compressed, to be read and inflated whole.
            let mut compressed = None;
            let read = header.and_then(|h| Ok((data?, h)));
            match read {
                Ok((buf, first_header)) if first_err.is_none() => {
                    if buf.len() as u64 != end - base {
                        return Err(MdfError::InvalidIndex(format!(
                            "short read at offset {base}: {} of {} bytes",
                            buf.len(),
                            end - base
                        )));
                    }
                    for (k, &(block, rel, len)) in pieces[i..j].iter().enumerate() {
                        let header = match (k, &first_header) {
                            (0, Some(h)) => Some(h.as_slice()),
                            _ => {
                                let at = (block.file_offset - base) as usize;
                                buf.get(at..at + 24)
                            }
                        };
                        if Self::is_dz_header(header) {
                            compressed = Some((i + k, BlockHeader::from_bytes(header.unwrap_or(&[]))?.block_len));
                            break;
                        }
                        let real_len = Self::verified_data_len(header, block, check.id)?;
                        if rel + len > real_len || (check.exact && real_len != Self::data_section_size(block)?) {
                            return Err(MdfError::InvalidIndex(format!(
                                "data block at offset {} holds {} data bytes but the index \
                                 expects {} (inconsistent file; rebuild the index)",
                                block.file_offset,
                                real_len,
                                if check.exact {
                                    Self::data_section_size(block)?
                                } else {
                                    rel + len
                                }
                            )));
                        }
                        let at = (block.file_offset + 24 + rel - base) as usize;
                        records.feed(&buf[at..at + len as usize], &mut f)?;
                    }
                }
                Ok(_) => {}
                Err(e) if probing => {
                    first_err.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
            if let Some((k, stored)) = compressed {
                let (block, rel, len) = pieces[k];
                let data = Self::inflate_block(&reader.read_range_cow(block.file_offset, stored)?, block, check)?;
                let slice = usize::try_from(rel + len)
                    .ok()
                    .and_then(|end| data.get(rel as usize..end));
                let Some(slice) = slice else {
                    return Err(MdfError::InvalidIndex(format!(
                        "compressed data block at offset {} holds {} data bytes but the index \
                         expects {} (inconsistent file; rebuild the index)",
                        block.file_offset,
                        data.len(),
                        rel + len
                    )));
                };
                records.feed(slice, &mut f)?;
                i = k + 1;
                continue;
            }
            i = j;
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        if block_start < window_end {
            return Err(MdfError::InvalidArgument(format!(
                "record window ending at {} exceeds the {} records held by the data blocks",
                start + count,
                block_start / size
            )));
        }
        Ok(())
    }

    /// Records a whole read of `group` decodes (for pre-allocation).
    pub(super) fn whole_read_records(group: &IndexedChannelGroup) -> Result<usize, MdfError> {
        Ok(Self::stored_records(group)? as usize)
    }

    /// Whether `group` has no records, whatever else it may lack (a recording
    /// that was never started has no data link and no signal data).
    pub(super) fn holds_no_records(group: &IndexedChannelGroup) -> bool {
        Self::checked_record_size(group).is_err() || Self::holds_records(group, 1).is_ok_and(|any| !any)
    }

    /// Whether the data blocks of `group` hold at least `count` records.
    /// Looks only at as many blocks as that takes.
    pub(super) fn holds_records(group: &IndexedChannelGroup, count: u64) -> Result<bool, MdfError> {
        Self::checked_record_size(group)?;
        let holds = |blocks: &[DataBlockInfo], size: u64| -> Result<bool, MdfError> {
            let wanted = count.saturating_mul(size);
            let mut bytes = 0u64;
            for block in blocks {
                if bytes >= wanted {
                    break;
                }
                bytes = bytes.saturating_add(Self::data_section_size(block)?);
            }
            Ok(bytes >= wanted)
        };
        Ok(holds(&group.data_blocks, group.data_stream_record_size())?
            && (!group.separate_invalidation() || holds(&group.invalidation_blocks, group.invalidation_bytes as u64)?))
    }

    /// Records held by a group's data blocks: the blocks form one byte
    /// stream (a record may straddle two of them); a trailing partial record
    /// does not count.
    fn stored_records(group: &IndexedChannelGroup) -> Result<u64, MdfError> {
        Self::checked_record_size(group)?;
        let records = |blocks: &[DataBlockInfo], size: u64| -> Result<u64, MdfError> {
            let mut bytes = 0u64;
            for block in blocks {
                bytes = bytes.saturating_add(Self::data_section_size(block)?);
            }
            Ok(bytes.checked_div(size).unwrap_or(u64::MAX))
        };
        let data = records(&group.data_blocks, group.data_stream_record_size())?;
        if group.separate_invalidation() {
            return Ok(data.min(records(&group.invalidation_blocks, group.invalidation_bytes as u64)?));
        }
        Ok(data)
    }

    /// Call `f` with every record of `group` in order (each call a run of
    /// whole records of [`Self::checked_record_size`] bytes): records split
    /// between data blocks are reassembled, and for `##LD` storage with
    /// `##DI` blocks every record is its data bytes followed by its
    /// invalidation bytes, as in a `##DT` record.
    pub(super) fn for_each_whole_records<R, F>(
        reader: &mut R,
        group: &IndexedChannelGroup,
        mut f: F,
    ) -> Result<(), MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
        F: FnMut(&[u8]) -> Result<(), MdfError>,
    {
        if !group.separate_invalidation() {
            let mut records = RecordCarry::new(Self::checked_record_size(group)?);
            return Self::for_each_data_section(reader, &group.data_blocks, BlockCheck::data(group), |section| {
                records.feed(section, &mut f)
            });
        }
        // Join the ##DV and ##DI streams a bounded slice of records at a
        // time, so a large column is never held in memory at once. With a
        // probing reader every slice is attempted, so one pass records every
        // missing block.
        let per_record = Self::checked_record_size(group)? as u64;
        Self::for_each_joined_slice(reader, group, (MAX_COALESCED_READ / per_record).max(1), f)
    }

    /// [`Self::for_each_whole_records`] for `##LD` + `##DI` storage, joining
    /// `step` records per slice.
    fn for_each_joined_slice<R, F>(
        reader: &mut R,
        group: &IndexedChannelGroup,
        step: u64,
        mut f: F,
    ) -> Result<(), MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
        F: FnMut(&[u8]) -> Result<(), MdfError>,
    {
        let records = Self::stored_records(group)?;
        let step = step.max(1);
        let mut first_err = None;
        let mut start = 0u64;
        while start < records {
            let count = step.min(records - start);
            match Self::for_each_window_records(reader, group, start, count, &mut f) {
                Ok(()) => {}
                Err(e) if reader.is_probing() => {
                    first_err.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
            start += count;
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// [`Self::for_each_whole_records`] for the records `[start, start +
    /// count)`: only the window's bytes are read.
    pub(super) fn for_each_window_records<R, F>(
        reader: &mut R,
        group: &IndexedChannelGroup,
        start: u64,
        count: u64,
        mut f: F,
    ) -> Result<(), MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
        F: FnMut(&[u8]) -> Result<(), MdfError>,
    {
        let record_size = Self::checked_record_size(group)?;
        if !group.separate_invalidation() {
            return Self::for_each_window_section(
                reader,
                &group.data_blocks,
                record_size,
                start,
                count,
                BlockCheck::data(group),
                f,
            );
        }
        let data_size = group.data_stream_record_size() as usize;
        let mut data = Vec::new();
        let mut bits = Vec::new();
        let first = match data_size {
            0 => Ok(()),
            n => {
                Self::for_each_window_section(reader, &group.data_blocks, n, start, count, BlockCheck::DV_EXACT, |s| {
                    data.extend_from_slice(s);
                    Ok(())
                })
            }
        };
        let second = Self::for_each_window_section(
            reader,
            &group.invalidation_blocks,
            group.invalidation_bytes as usize,
            start,
            count,
            BlockCheck::DI_EXACT,
            |s| {
                bits.extend_from_slice(s);
                Ok(())
            },
        );
        first?;
        second?;
        Self::join_records(group, &data, &bits, &mut f)
    }

    /// Join a run of data-byte records and the matching invalidation-byte
    /// records into whole records, passed to `f` in runs.
    fn join_records(
        group: &IndexedChannelGroup,
        data: &[u8],
        bits: &[u8],
        f: &mut impl FnMut(&[u8]) -> Result<(), MdfError>,
    ) -> Result<(), MdfError> {
        let data_size = group.data_stream_record_size() as usize;
        let inval_size = group.invalidation_bytes as usize;
        let records = match data_size {
            0 => bits.len() / inval_size,
            n => (data.len() / n).min(bits.len() / inval_size),
        };
        const RUN: usize = 64 * 1024;
        let mut run = Vec::with_capacity(records.min(RUN) * (data_size + inval_size));
        for first in (0..records).step_by(RUN) {
            run.clear();
            for r in first..(first + RUN).min(records) {
                run.extend_from_slice(&data[r * data_size..(r + 1) * data_size]);
                run.extend_from_slice(&bits[r * inval_size..(r + 1) * inval_size]);
            }
            f(&run)?;
        }
        Ok(())
    }

    /// Number of records of `group`.
    ///
    /// The same rule as the in-memory reader (`RawDataGroup::records`): the
    /// whole records in the data blocks, whatever the group's cycle count
    /// says (0 in a file that was never finalized). A group that stores no
    /// bytes per record (a virtual time channel) has only its cycle count; it
    /// is limited to the most records of any group that uses it as its
    /// master and does store data.
    pub(super) fn records(&self, group: &IndexedChannelGroup) -> Result<u64, MdfError> {
        if Self::stores_records(group) {
            return Self::stored_records(group);
        }
        Ok(match self.user_of(group) {
            Some((_, records)) => group.record_count.min(records),
            None => group.record_count,
        })
    }

    /// Whether stored data confirms that `group` has the
    /// [`records`](Self::records) it claims.
    pub(super) fn records_confirmed(&self, group: &IndexedChannelGroup) -> Result<bool, MdfError> {
        let records = self.records(group)?;
        if Self::stores_records(group) {
            return Ok(self.confirmed(group, records));
        }
        Ok(self
            .user_of(group)
            .is_some_and(|(user, _)| self.confirmed(user, records)))
    }

    pub(super) fn stores_records(group: &IndexedChannelGroup) -> bool {
        group.data_stream_record_size() + group.stored_invalidation_bytes() as u64 > 0
    }

    /// The group with data and the most records whose time axis is in `group`,
    /// and their number: the first one that has all the records of `group`.
    fn user_of(&self, group: &IndexedChannelGroup) -> Option<(&IndexedChannelGroup, u64)> {
        let me = self.channel_groups.iter().position(|g| std::ptr::eq(g, group))?;
        let users = self
            .channel_groups
            .iter()
            .filter(|g| g.master_group == Some(me) && !g.data_blocks.is_empty())
            .filter_map(|g| Self::stored_records(g).ok().map(|n| (g, n)));
        let mut most: Option<(&IndexedChannelGroup, u64)> = None;
        for user in users {
            if most.is_none_or(|(_, n)| user.1 > n) {
                most = Some(user);
            }
            if most.is_some_and(|(_, n)| n >= group.record_count) {
                break;
            }
        }
        most
    }

    fn confirmed(&self, group: &IndexedChannelGroup, records: u64) -> bool {
        let blocks = &group.data_blocks;
        // Without a file size, nothing says that the blocks exist.
        if self.file_size == 0 || blocks.iter().any(|b| b.size_in(self.file_size) < b.size) {
            return false; // The file was cut off: the length is only a claim.
        }
        let stored = blocks.iter().fold(0u64, |n, b| n.saturating_add(b.size));
        confirms_records(records, stored, blocks.iter().any(|b| b.is_compressed))
    }
}

#[cfg(test)]
mod list_data_tests {
    use super::MdfIndex;
    use crate::blocks::common::DataType;
    use crate::column::{ColumnOptions, to_column_oriented_bytes};
    use crate::io::BorrowedSliceReader;
    use crate::writer::MdfWriter;

    /// A column file whose `Temp` column is `##LD` + `##DV` + `##DI`.
    fn column_file() -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("src.mf4");
        let mut w = MdfWriter::new(path.to_str().unwrap()).unwrap();
        w.init_mdf_file().unwrap();
        let cg = w.add_channel_group_with(None, |_| {}).unwrap();
        let t = w
            .add_channel_preserving_offsets(&cg, None, |c| {
                c.data_type = DataType::FloatLE;
                c.bit_count = 64;
                c.name = Some("Time".into());
            })
            .unwrap();
        w.set_time_channel(&t).unwrap();
        w.add_channel_preserving_offsets(&cg, Some(&t), |c| {
            c.data_type = DataType::FloatLE;
            c.byte_offset = 8;
            c.bit_count = 32;
            c.flags = 0x02;
            c.name = Some("Temp".into());
        })
        .unwrap();
        w.start_data_block_for_cg_raw(&cg, 0, 12, 1).unwrap();
        for i in 0..1000u64 {
            let mut r = (i as f64).to_le_bytes().to_vec();
            r.extend_from_slice(&(i as f32).to_le_bytes());
            r.push(u8::from(i % 7 == 3));
            w.write_raw_record(&cg, &r).unwrap();
        }
        w.finish_data_block(&cg).unwrap();
        w.finalize().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        to_column_oriented_bytes(
            &bytes,
            &ColumnOptions {
                block_size: 256,
                ..Default::default()
            },
        )
        .unwrap()
        .0
    }

    #[test]
    fn joined_slices_do_not_depend_on_the_slice_size() {
        let bytes = column_file();
        let index = MdfIndex::from_bytes(bytes.clone()).unwrap();
        let group = index
            .channel_groups
            .iter()
            .find(|g| g.separate_invalidation())
            .expect("an ##LD + ##DI group");
        assert!(group.data_blocks.len() > 1, "several ##DV blocks");
        let joined = |step: u64| {
            let mut out = Vec::new();
            let mut reader = BorrowedSliceReader { data: &bytes };
            MdfIndex::for_each_joined_slice(&mut reader, group, step, |run| {
                out.extend_from_slice(run);
                Ok(())
            })
            .unwrap();
            out
        };
        let whole = joined(u64::MAX);
        assert_eq!(whole.len(), 1000 * 5, "4 data bytes + 1 invalidation byte per record");
        for step in [1, 7, 64, 999, 1000] {
            assert_eq!(joined(step), whole, "step {step}");
        }
        // Record 3 is invalid, record 4 is not.
        assert_eq!((whole[3 * 5 + 4], whole[4 * 5 + 4]), (1, 0));
    }

    /// One 800-byte block of 8-byte records at offset 0.
    fn one_block() -> Vec<super::DataBlockInfo> {
        vec![super::DataBlockInfo::plain(0, 824)]
    }

    #[test]
    fn a_probe_inside_a_block_records_header_and_data_in_one_pass() {
        use crate::fragments::{FragmentStore, RecordingRangeReader};
        let store = FragmentStore::new();
        let mut reader = RecordingRangeReader::new(&store, false, 0);
        let result =
            MdfIndex::for_each_window_section(&mut reader, &one_block(), 8, 10, 1, super::BlockCheck::ANY, |_| Ok(()));
        assert!(result.is_err());
        let mut misses = reader.misses.clone();
        misses.sort();
        assert_eq!(misses, vec![(0, 24), (24 + 80, 8)], "header and record, in one pass");
    }

    #[test]
    fn forged_block_offsets_error_instead_of_overflowing() {
        let blocks = vec![super::DataBlockInfo::plain(u64::MAX - 10, 824)];
        let mut reader = BorrowedSliceReader { data: &[] };
        for start in [0, 10] {
            let result = MdfIndex::for_each_window_section(
                &mut reader,
                &blocks,
                8,
                start,
                1,
                super::BlockCheck::ANY,
                |_| Ok(()),
            );
            assert!(result.is_err(), "window at record {start}");
        }
    }
}
