//! The byte ranges that hold a channel's values.

use super::{IndexedChannel, IndexedChannelGroup, MdfIndex};
use crate::blocks::common::DataType;
use crate::error::MdfError;
#[cfg(feature = "wasm")]
use crate::fragments::{BLOCK_GAP_BRIDGE, merge_ranges_bridging};
use crate::types::GroupRef;

impl MdfIndex {
    /// Get the exact byte ranges needed to read all data for a specific channel
    ///
    /// Returns a vector of (file_offset, length) tuples representing the byte ranges
    /// that need to be read from the file to get all data for the specified channel.
    ///
    /// # Arguments
    /// * `group_index` - Index of the channel group
    /// * `channel_index` - Index of the channel within the group
    ///
    /// # Returns
    /// * `Ok(Vec<(u64, u64)>)` - Vector of (offset, length) byte ranges
    /// * `Err(MdfError)` - If indices are invalid or channel type not supported
    pub(crate) fn get_channel_byte_ranges(
        &self,
        group_index: usize,
        channel_index: usize,
    ) -> Result<Vec<(u64, u64)>, MdfError> {
        let group = self
            .channel_groups
            .get(group_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid group index".to_string()))?;

        let channel = group
            .channels
            .get(channel_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid channel index".to_string()))?;

        // VLSD channels not supported for byte range calculation
        Self::ensure_not_vlsd(channel)?;

        // For regular channels, calculate byte ranges from data blocks
        self.calculate_regular_channel_byte_ranges(group, channel)
    }

    /// Get the exact byte ranges for a specific record range of a channel
    ///
    /// This is useful when you only want to read a subset of records rather than all data.
    ///
    /// # Arguments
    /// * `group_index` - Index of the channel group
    /// * `channel_index` - Index of the channel within the group
    /// * `start_record` - Starting record index (0-based)
    /// * `record_count` - Number of records to read
    ///
    /// # Returns
    /// * `Ok(Vec<(u64, u64)>)` - Vector of (offset, length) byte ranges
    /// * `Err(MdfError)` - If indices are invalid, range is out of bounds, or channel type not supported
    pub(crate) fn get_channel_byte_ranges_for_records(
        &self,
        group_index: usize,
        channel_index: usize,
        start_record: u64,
        record_count: u64,
    ) -> Result<Vec<(u64, u64)>, MdfError> {
        let group = self
            .channel_groups
            .get(group_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid group index".to_string()))?;

        let channel = group
            .channels
            .get(channel_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid channel index".to_string()))?;

        // Validate record range with checked arithmetic (forged inputs must
        // error, not wrap), and without underflowing when record_count == 0.
        let end_record = start_record.checked_add(record_count).ok_or_else(|| {
            MdfError::BlockSerializationError(format!(
                "Record range overflow: start {} + count {}",
                start_record, record_count
            ))
        })?;
        let total = self.records(group)?.0;
        if end_record > total {
            return Err(MdfError::BlockSerializationError(format!(
                "Record range starting at {start_record} for {record_count} records exceeds total records {total}"
            )));
        }

        // VLSD channels not supported for byte range calculation
        Self::ensure_not_vlsd(channel)?;

        self.calculate_channel_byte_ranges_for_records(group, channel, start_record, record_count)
    }

    /// Calculate byte ranges for a regular (non-VLSD) channel for all records
    fn calculate_regular_channel_byte_ranges(
        &self,
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
    ) -> Result<Vec<(u64, u64)>, MdfError> {
        self.calculate_channel_byte_ranges_for_records(group, channel, 0, self.records(group)?.0)
    }

    /// Calculate byte ranges for a regular channel for a specific record range
    fn calculate_channel_byte_ranges_for_records(
        &self,
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
        start_record: u64,
        record_count: u64,
    ) -> Result<Vec<(u64, u64)>, MdfError> {
        // Record structure in the data blocks: record_id + data_bytes (+
        // invalidation bytes, unless an `##LD` list stores them apart).
        Self::checked_record_size(group)?;
        let record_size = group.data_stream_record_size() as usize;
        let channel_offset_in_record = group.record_id_len as usize + channel.byte_offset as usize;

        // Calculate how many bytes this channel needs per record
        let channel_bytes_per_record = if matches!(
            channel.data_type,
            DataType::StringLatin1
                | DataType::StringUtf8
                | DataType::StringUtf16LE
                | DataType::StringUtf16BE
                | DataType::ByteArray
                | DataType::MimeSample
                | DataType::MimeStream
        ) {
            channel.bit_count as usize / 8
        } else {
            (channel.bit_offset as usize + channel.bit_count as usize)
                .div_ceil(8)
                .max(1)
        };

        // The data blocks form one byte stream in which record `r`'s field
        // occupies `[r·size + offset, r·size + offset + len)`; a record (and
        // even the field) may straddle two blocks. Per block, return the span
        // from the first to the last field byte of the selected records it
        // holds.
        let size = record_size as u64;
        let (field_offset, field_len) = (channel_offset_in_record as u64, channel_bytes_per_record as u64);
        let end_record = start_record + record_count;
        let mut byte_ranges = Vec::new();
        let mut block_start = 0u64; // stream offset of the block's first data byte

        for data_block in &group.data_blocks {
            if data_block.is_compressed {
                return Err(MdfError::BlockSerializationError(
                    "Compressed blocks not supported for byte range calculation".to_string(),
                ));
            }
            let block_end = block_start.saturating_add(Self::data_section_size(data_block)?);
            if record_count == 0 || field_len == 0 || block_start >= end_record.saturating_mul(size) {
                break;
            }
            // Selected records whose field intersects [block_start, block_end):
            // r·size + offset < block_end and r·size + offset + len > block_start.
            let first = (block_start + 1)
                .saturating_sub(field_offset + field_len)
                .div_ceil(size);
            let first = first.max(start_record);
            let last = match block_end.checked_sub(field_offset + 1) {
                Some(v) => (v / size).min(end_record - 1),
                None => {
                    block_start = block_end;
                    continue;
                }
            };
            if first <= last {
                let lo = (first * size + field_offset).max(block_start);
                let hi = (last * size + field_offset + field_len).min(block_end);
                if lo < hi {
                    byte_ranges.push((data_block.file_offset + 24 + (lo - block_start), hi - lo));
                }
            }
            block_start = block_end;
        }

        Ok(byte_ranges)
    }

    /// Byte ranges occupied by a channel across the whole file, by name.
    ///
    /// Each tuple is `(offset, length)`, accounting for the channel's position
    /// in the record layout and any data-block splitting. Resolves the first
    /// channel matching `name`. Power-user entry point for issuing HTTP-range
    /// or S3 partial reads yourself.
    ///
    /// Note: each returned range is one *coalesced* span per data-block
    /// fragment, running from the first byte of the channel in the fragment's
    /// first record to its last byte in the fragment's last record (clipped
    /// at the fragment's edges when a record — or the channel's field itself
    /// — is split between two fragments). Because records interleave all
    /// channels of the group, the span **includes the bytes of the other
    /// channels** lying between this channel's samples.
    ///
    /// Pass `group` to resolve the channel in the group(s) with that name, or
    /// in the group at that position. Refused for VLSD channels (use `read` / `values`).
    pub fn byte_ranges(&self, name: &str, group: impl Into<GroupRef>) -> Result<Vec<(u64, u64)>, MdfError> {
        let (g, c) = self.locate_checked(name, &group.into())?;
        self.get_channel_byte_ranges(g, c)
    }

    /// Byte ranges for a record window of a channel, by name.
    ///
    /// `start_record` is 0-based. Errors if `start_record + record_count`
    /// exceeds the records available. Useful for paging through a large
    /// channel. See [`MdfIndex::byte_ranges`] for what each returned span
    /// covers.
    pub fn byte_ranges_for_records(
        &self,
        name: &str,
        start_record: u64,
        record_count: u64,
        group: impl Into<GroupRef>,
    ) -> Result<Vec<(u64, u64)>, MdfError> {
        let (g, c) = self.locate_checked(name, &group.into())?;
        self.get_channel_byte_ranges_for_records(g, c, start_record, record_count)
    }

    /// Every data block a whole-channel read touches: the group's (`##DV` and
    /// `##DI` for `##LD` storage), the channel's `##SD` blocks and, with
    /// `with_master`, those of a master in another group. Nearby blocks are
    /// joined into one range.
    #[cfg(feature = "wasm")]
    pub(crate) fn signal_ranges(&self, g: usize, c: usize, with_master: bool) -> Result<Vec<(u64, u64)>, MdfError> {
        let (group, channel) = self.group_and_channel(g, c)?;
        let blocks = |group: &'_ IndexedChannelGroup| {
            let all = group.data_blocks.iter().chain(&group.invalidation_blocks);
            all.map(|b| (b.file_offset, b.size)).collect::<Vec<_>>()
        };
        let mut ranges = blocks(group);
        ranges.extend(channel.vlsd_data_blocks.iter().map(|b| (b.file_offset, b.size)));
        if with_master
            && let Some((mg, _)) = self.master_location(g, c)
            && mg != g
        {
            ranges.extend(blocks(&self.channel_groups[mg]));
        }
        if let Some((offset, size)) = ranges.iter().find(|(_, size)| *size < 24) {
            return Err(MdfError::BlockSerializationError(format!(
                "invalid index: data block at offset {offset} has size {size} (smaller than the \
                 24-byte block header)"
            )));
        }
        Ok(merge_ranges_bridging(ranges, BLOCK_GAP_BRIDGE))
    }
}
