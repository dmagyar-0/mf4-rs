//! Decoding records and signal data into values.

use super::sections::BlockCheck;
use super::{DataBlockInfo, IndexedChannel, IndexedChannelGroup, MdfIndex};
use crate::blocks::common::{BlockHeader, BlockParse};
use crate::blocks::conversion::{ConversionBlock, ConversionType};
use crate::error::MdfError;
use crate::io::{BorrowedSliceReader, ByteRangeReader};
use crate::parsing::decoder::{
    DecodedValue, check_value_validity, decode_channel_value, decode_channel_value_with_validity,
    decode_f64_from_record, vlsd_offset,
};
use crate::parsing::record_stream::{MAX_UNBACKED_RECORDS, RecordCarry, unbacked_records_error};
use std::borrow::Cow;

impl MdfIndex {
    /// Error for VLSD channels on the byte-range calculation paths.
    ///
    /// A VLSD channel's fixed record field holds an 8-byte offset into a
    /// separate `##SD` stream, not the value bytes, so a static
    /// `(offset, length)` range cannot describe where a sample's payload
    /// lives. Value reads (`read` / `values`) resolve the indirection and are
    /// fully supported; only byte-range calculation refuses VLSD channels.
    pub(super) fn ensure_not_vlsd(channel: &IndexedChannel) -> Result<(), MdfError> {
        if channel.channel_type == 1 {
            return Err(MdfError::BlockSerializationError(format!(
                "byte ranges cannot represent offset-indirected VLSD channel '{}'; \
                 use read()/values() instead",
                channel.name.as_deref().unwrap_or("<unnamed>")
            )));
        }
        Ok(())
    }

    /// Read channel values using the index and a byte range reader.
    ///
    /// Internal positional helper — the public entry point is
    /// [`MdfReader::values`], which resolves channels by name.
    ///
    /// # Returns
    /// A vector of `Option<DecodedValue>` where:
    /// - `Some(value)` represents a valid decoded value
    /// - `None` represents an invalid value (invalidation bit set or decoding failed)
    pub(crate) fn read_channel_values<R: ByteRangeReader<Error = MdfError>>(
        &self,
        group_index: usize,
        channel_index: usize,
        raw: bool,
        reader: &mut R,
    ) -> Result<Vec<Option<DecodedValue>>, MdfError> {
        let group = self
            .channel_groups
            .get(group_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid group index".to_string()))?;

        let channel = group
            .channels
            .get(channel_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid channel index".to_string()))?;

        let conversion = self.read_conversion(channel, reader, raw)?;

        if channel.is_virtual() {
            return self.virtual_values(group, 0, self.records(group)?.0, conversion.as_deref());
        }
        if Self::holds_no_records(group) {
            return Ok(Vec::new());
        }
        if channel.channel_type == 1 {
            return self.read_vlsd_channel_values(group, channel, conversion.as_deref(), reader);
        }

        // For regular channels, read from data blocks
        self.read_regular_channel_values(group, channel, conversion.as_deref(), reader)
    }

    /// Values of a virtual channel (`cn_type` 3/6) for records
    /// `[start, start + count)`: the raw value is the record index, converted
    /// through the channel's conversion (MDF 4.1 §6.6.3).
    fn virtual_values(
        &self,
        group: &IndexedChannelGroup,
        start: u64,
        count: u64,
        conversion: Option<&ConversionBlock>,
    ) -> Result<Vec<Option<DecodedValue>>, MdfError> {
        self.check_window(group, start, count)?;
        if count > MAX_UNBACKED_RECORDS && !self.records(group)?.1 {
            return Err(unbacked_records_error(count));
        }
        Self::apply_to_indices(start..start + count, conversion)
    }

    pub(super) fn apply_to_indices(
        records: std::ops::Range<u64>,
        conversion: Option<&ConversionBlock>,
    ) -> Result<Vec<Option<DecodedValue>>, MdfError> {
        let count = records.end.saturating_sub(records.start);
        let mut values = Vec::with_capacity((count as usize).min(1 << 24));
        for i in records {
            let raw = DecodedValue::UnsignedInteger(i);
            values.push(Some(match conversion {
                Some(conv) => conv.apply_decoded(raw, &[])?,
                None => raw,
            }));
        }
        Ok(values)
    }

    /// Read the samples of the channel at `(g, c)` for the record window
    /// `[start, start + count)` only.
    ///
    /// For a regular channel only the bytes of the window's records are read
    /// (one range per data block the window touches, plus that block's
    /// 24-byte header, which is verified). A VLSD channel is read in full and
    /// sliced, since its payloads sit in a separate stream.
    pub(crate) fn read_channel_values_window<R: ByteRangeReader<Error = MdfError>>(
        &self,
        g: usize,
        c: usize,
        start: u64,
        count: u64,
        raw: bool,
        reader: &mut R,
    ) -> Result<Vec<Option<DecodedValue>>, MdfError> {
        let (group, channel) = self.group_and_channel(g, c)?;
        self.check_window(group, start, count)?;
        let conversion = self.read_conversion(channel, reader, raw)?;
        self.window_values(group, channel, conversion.as_deref(), start, count, reader)
    }

    fn window_values<R: ByteRangeReader<Error = MdfError>>(
        &self,
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
        conversion: Option<&ConversionBlock>,
        start: u64,
        count: u64,
        reader: &mut R,
    ) -> Result<Vec<Option<DecodedValue>>, MdfError> {
        if channel.is_virtual() {
            return self.virtual_values(group, start, count, conversion);
        }
        if Self::holds_no_records(group) {
            return Ok(Vec::new());
        }
        if channel.channel_type == 1 {
            return self.read_vlsd_window_values(group, channel, conversion, start, count, reader);
        }
        let record_size = Self::checked_record_size(group)?;
        let temp_cb = channel.to_decode_only_channel_block();
        let mut values = Vec::with_capacity((count as usize).min(1 << 24));
        Self::for_each_window_records(reader, group, start, count, |data| {
            Self::decode_records_to_values(data, record_size, group, conversion, &temp_cb, &mut values)
        })?;
        Ok(values)
    }

    /// `f64` variant of [`window_values`](Self::window_values) (invalid or
    /// non-numeric samples are NaN).
    pub(super) fn window_values_f64<R: ByteRangeReader<Error = MdfError>>(
        &self,
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
        conversion: Option<&ConversionBlock>,
        start: u64,
        count: u64,
        reader: &mut R,
    ) -> Result<Vec<f64>, MdfError> {
        if channel.is_virtual() || channel.channel_type == 1 {
            let vals = self.window_values(group, channel, conversion, start, count, reader)?;
            return Ok(Self::vlsd_values_to_f64(vals));
        }
        if Self::holds_no_records(group) {
            return Ok(Vec::new());
        }
        let record_size = Self::checked_record_size(group)?;
        let temp_cb = channel.to_decode_only_channel_block();
        let linear_coeffs = Self::get_linear_coeffs(conversion);
        let mut values = Vec::with_capacity((count as usize).min(1 << 24));
        Self::for_each_window_records(reader, group, start, count, |data| {
            Self::decode_records_to_f64(
                data,
                record_size,
                group,
                channel,
                conversion,
                &temp_cb,
                linear_coeffs,
                conversion.is_some(),
                &mut values,
            )
        })?;
        Ok(values)
    }

    /// Resolve a channel's conversion for reading.
    ///
    /// Prefers a conversion already resolved into the index (local-file /
    /// in-memory builds, and older serialized indexes). Otherwise — the remote
    /// / range-reader build path, which records only
    /// [`IndexedChannel::conversion_addr`] — it fetches the `##CC` block and
    /// resolves its dependency chain through `reader`, exactly when the caller
    /// asks to read values. Returns `None` when the channel has no conversion.
    pub(super) fn resolve_conversion<'c, R: ByteRangeReader<Error = MdfError>>(
        &self,
        channel: &'c IndexedChannel,
        reader: &mut R,
    ) -> Result<Option<Cow<'c, ConversionBlock>>, MdfError> {
        if let Some(conv) = &channel.conversion {
            return Ok(Some(Cow::Borrowed(conv)));
        }
        if channel.conversion_addr == 0 {
            return Ok(None);
        }
        let addr = channel.conversion_addr;
        let header_bytes = reader.read_range(addr, 24)?;
        let header = BlockHeader::from_bytes(&header_bytes)?;
        if header.id != "##CC" {
            return Err(MdfError::BlockIDError {
                actual: header.id,
                expected: "##CC".to_string(),
            });
        }
        let full = reader.read_range(addr, header.block_len)?;
        let mut cc = ConversionBlock::from_bytes(&full)?;
        cc.resolve_via_reader_within(reader, addr, self.file_size)?;
        Ok(Some(Cow::Owned(cc)))
    }

    /// The conversion a read applies: none for a `raw` read (the stored
    /// values are wanted, so a deferred conversion is not even fetched),
    /// else [`resolve_conversion`](Self::resolve_conversion).
    pub(super) fn read_conversion<'c, R: ByteRangeReader<Error = MdfError>>(
        &self,
        channel: &'c IndexedChannel,
        reader: &mut R,
        raw: bool,
    ) -> Result<Option<Cow<'c, ConversionBlock>>, MdfError> {
        if raw {
            return Ok(None);
        }
        self.resolve_conversion(channel, reader)
    }

    /// Resolve the conversion of the channel at `(g, c)` using `reader`,
    /// following the same lazy rules as the read paths.
    #[cfg(any(feature = "http", feature = "wasm"))]
    pub(crate) fn resolve_channel_conversion<R: ByteRangeReader<Error = MdfError>>(
        &self,
        g: usize,
        c: usize,
        reader: &mut R,
    ) -> Result<Option<ConversionBlock>, MdfError> {
        let channel = self
            .channel_groups
            .get(g)
            .and_then(|grp| grp.channels.get(c))
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid channel index".to_string()))?;
        Ok(self.resolve_conversion(channel, reader)?.map(Cow::into_owned))
    }

    /// The channels whose conversion a read of `targets` still has to fetch:
    /// the channels themselves unless `raw`, their time axes when `with_axis`,
    /// and what a search of a time window reads when `time_window`. Channels
    /// that share a conversion block are listed once.
    #[cfg(any(feature = "http", feature = "wasm"))]
    pub(crate) fn deferred_conversions(
        &self,
        targets: &[(usize, usize)],
        raw: bool,
        with_axis: bool,
        time_window: bool,
    ) -> Vec<(usize, usize)> {
        let mut seen = std::collections::HashSet::new();
        let mut deferred = Vec::new();
        for &(g, c) in targets {
            let own = (!raw).then_some((g, c));
            let axis = if with_axis { self.master_location(g, c) } else { None };
            let searched = if time_window {
                self.time_axis_location(g, c)
            } else {
                None
            };
            for (tg, tc) in own.into_iter().chain(axis).chain(searched) {
                let channel = &self.channel_groups[tg].channels[tc];
                if channel.conversion.is_none() && channel.conversion_addr != 0 && seen.insert(channel.conversion_addr)
                {
                    deferred.push((tg, tc));
                }
            }
        }
        deferred
    }

    /// Fetch and resolve the conversions of `channels` once, so that a reader
    /// that keeps what it read ([`CachingRangeReader`](crate::io::CachingRangeReader))
    /// serves them to the reads that follow.
    #[cfg(feature = "http")]
    pub(super) fn prime_conversions<R: ByteRangeReader<Error = MdfError>>(
        &self,
        channels: &[(usize, usize)],
        reader: &mut R,
    ) -> Result<(), MdfError> {
        channels
            .iter()
            .try_for_each(|&(g, c)| self.resolve_channel_conversion(g, c, reader).map(drop))
    }

    /// The byte ranges still missing from `store` to resolve the conversions of
    /// `channels`; empty once all of them can be resolved. Every channel is
    /// tried, so one pass reports the gaps of all.
    #[cfg(feature = "wasm")]
    pub(crate) fn missing_conversion_ranges(
        &self,
        channels: &[(usize, usize)],
        store: &crate::fragments::FragmentStore,
    ) -> Result<Vec<(u64, u64)>, MdfError> {
        let mut reader = crate::fragments::RecordingRangeReader {
            store,
            misses: Vec::new(),
            whole_request: false,
        };
        for &(g, c) in channels {
            let before = reader.misses.len();
            if let Err(e) = self.resolve_channel_conversion(g, c, &mut reader)
                && reader.misses.len() == before
            {
                // Not a missing range: the conversion cannot be resolved.
                return Err(e);
            }
        }
        Ok(reader.misses)
    }

    /// Extract linear conversion coefficients (a, b) for inline application.
    fn get_linear_coeffs(conversion: Option<&ConversionBlock>) -> Option<(f64, f64)> {
        conversion.and_then(|conv| {
            if conv.cc_type == ConversionType::Linear && conv.cc_val.len() >= 2 {
                Some((conv.cc_val[0], conv.cc_val[1]))
            } else {
                None
            }
        })
    }

    /// Read values for a regular (non-VLSD) channel using byte range reader
    fn read_regular_channel_values<R: ByteRangeReader<Error = MdfError>>(
        &self,
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
        conversion: Option<&ConversionBlock>,
        reader: &mut R,
    ) -> Result<Vec<Option<DecodedValue>>, MdfError> {
        let record_size = Self::checked_record_size(group)?;
        let total_records = Self::whole_read_records(group)?;
        // Cap the pre-allocation: `total_records` derives from index-supplied
        // block sizes, and a forged value must not abort on allocation. The
        // vector still grows as needed; real reads fail earlier at the reader.
        let mut values = Vec::with_capacity(total_records.min(1 << 24));
        let temp_cb = channel.to_decode_only_channel_block();

        // Records split between two blocks are reassembled.
        Self::for_each_whole_records(reader, group, |run| {
            Self::decode_records_to_values(run, record_size, group, conversion, &temp_cb, &mut values)
        })?;

        Ok(values)
    }

    /// Read values for a VLSD channel (channel type 1) via a byte-range reader.
    ///
    /// The channel's fixed record field holds an 8-byte little-endian virtual
    /// offset into the concatenation of the `##SD` fragments' data sections;
    /// at that offset lives one `[u32 length][payload]` entry. This resolves
    /// each record's offset into the captured fragment chain and decodes the
    /// payload, preserving one value per record so [`Signal`] timestamps stay
    /// aligned and per-record invalidation can be honoured.
    fn read_vlsd_channel_values<R: ByteRangeReader<Error = MdfError>>(
        &self,
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
        conversion: Option<&ConversionBlock>,
        reader: &mut R,
    ) -> Result<Vec<Option<DecodedValue>>, MdfError> {
        Self::check_vlsd_readable(group, channel)?;

        // The SD fragments' data sections form one virtual stream (an entry
        // may continue from one fragment into the next).
        let mut stream: Vec<u8> = Vec::new();
        for db in &channel.vlsd_data_blocks {
            let bytes = Self::read_vlsd_fragment(reader, db)?;
            stream.extend_from_slice(&bytes);
        }
        let stream_len = stream.len() as u64;

        let record_size = Self::checked_record_size(group)?;
        let record_id_len = group.record_id_len as usize;
        let cg_data_bytes = group.record_size;
        let has_invalidation = group.stored_invalidation_bytes() > 0;
        let all_invalid = channel.flags & 0x1 != 0;

        // A fixed-record channel block (data == 0) drives the validity check;
        // a separate VLSD block (data != 0) drives payload decoding.
        let validity_cb = channel.to_decode_only_channel_block();
        let mut payload_cb = channel.to_decode_only_channel_block();
        payload_cb.data = 1;

        let total_records = Self::whole_read_records(group)?;
        let mut values = Vec::with_capacity(total_records.min(1 << 24));

        // Records split between two blocks are reassembled.
        Self::for_each_whole_records(reader, group, |block_data| {
            let record_count = block_data.len() / record_size;
            for i in 0..record_count {
                let record = &block_data[i * record_size..(i + 1) * record_size];

                if all_invalid
                    || (has_invalidation && !check_value_validity(record, record_id_len, cg_data_bytes, &validity_cb))
                {
                    values.push(None);
                    continue;
                }

                // The record's offset into the signal-data stream (read like
                // `Mdf` does: an unsigned field of the channel's bit count).
                let virtual_offset = vlsd_offset(&validity_cb, record, record_id_len)?;

                if virtual_offset >= stream_len {
                    return Err(MdfError::BlockSerializationError(format!(
                        "VLSD inline offset {} is past the end of the {}-byte signal-data stream",
                        virtual_offset, stream_len
                    )));
                }

                let pos = virtual_offset as usize;
                if pos + 4 > stream.len() {
                    return Err(MdfError::BlockSerializationError(format!(
                        "VLSD entry at virtual offset {} is truncated: no room for its \
                         length prefix in the {}-byte signal-data stream",
                        virtual_offset, stream_len
                    )));
                }
                let len = u32::from_le_bytes(stream[pos..pos + 4].try_into().unwrap()) as usize;
                let start = pos + 4;
                let end = match start.checked_add(len) {
                    Some(e) if e <= stream.len() => e,
                    _ => {
                        return Err(MdfError::BlockSerializationError(format!(
                            "VLSD entry at virtual offset {} declares length {} which \
                             runs past the end of the {}-byte signal-data stream",
                            virtual_offset, len, stream_len
                        )));
                    }
                };
                let payload = &stream[start..end];

                if let Some(value) = decode_channel_value(payload, 0, &payload_cb) {
                    let final_value = if let Some(conversion) = conversion {
                        conversion.apply_decoded(value, &[])?
                    } else {
                        value
                    };
                    values.push(Some(final_value));
                } else {
                    values.push(None);
                }
            }
            Ok(())
        })?;

        Ok(values)
    }

    /// Refuse VLSD channels the index reader cannot decode (missing signal
    /// data). The offset field is checked per valid record, as `Mdf` does.
    fn check_vlsd_readable(_group: &IndexedChannelGroup, channel: &IndexedChannel) -> Result<(), MdfError> {
        // A VLSD channel without a data link has no signal data at all —
        // rebuilding the index cannot help, so distinguish it from an index
        // built before VLSD chains were captured.
        if channel.vlsd_data_blocks.is_empty() {
            if channel.vlsd_data_address.is_none() {
                return Err(MdfError::BlockSerializationError(format!(
                    "VLSD channel '{}' has no signal data (its ##SD data link is 0)",
                    channel.name.as_deref().unwrap_or("<unnamed>")
                )));
            }
            return Err(MdfError::BlockSerializationError(format!(
                "VLSD channel '{}' has no signal-data fragments recorded in the index; \
                 rebuild the index with this version to read it",
                channel.name.as_deref().unwrap_or("<unnamed>")
            )));
        }

        // The offset field itself is read per valid record (`vlsd_offset`,
        // as `Mdf` does): an unusable field only fails a read that needs it.
        Ok(())
    }

    /// Window read of a VLSD channel: decode only records
    /// `[start, start + count)`, fetching their inline offsets and then just
    /// the slice of the signal-data stream those offsets point into (one
    /// read, plus one more if the last entry runs past it) — not the whole
    /// stream.
    fn read_vlsd_window_values<R: ByteRangeReader<Error = MdfError>>(
        &self,
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
        conversion: Option<&ConversionBlock>,
        start: u64,
        count: u64,
        reader: &mut R,
    ) -> Result<Vec<Option<DecodedValue>>, MdfError> {
        Self::check_vlsd_readable(group, channel)?;
        let record_size = Self::checked_record_size(group)?;
        let record_id_len = group.record_id_len as usize;
        let has_invalidation = group.stored_invalidation_bytes() > 0;
        let all_invalid = channel.flags & 0x1 != 0;
        let validity_cb = channel.to_decode_only_channel_block();
        let mut payload_cb = channel.to_decode_only_channel_block();
        payload_cb.data = 1;

        // Inline offsets of the window's records (None = invalid sample).
        let mut offsets: Vec<Option<u64>> = Vec::with_capacity((count as usize).min(1 << 24));
        Self::for_each_window_records(reader, group, start, count, |data| {
            for record in data.chunks_exact(record_size) {
                if all_invalid
                    || (has_invalidation
                        && !check_value_validity(record, record_id_len, group.record_size, &validity_cb))
                {
                    offsets.push(None);
                    continue;
                }
                offsets.push(Some(vlsd_offset(&validity_cb, record, record_id_len)?));
            }
            Ok(())
        })?;

        // Virtual start of each ##SD fragment in the concatenated stream.
        let mut frag_starts = Vec::with_capacity(channel.vlsd_data_blocks.len());
        let mut stream_len = 0u64;
        for db in &channel.vlsd_data_blocks {
            frag_starts.push(stream_len);
            stream_len = stream_len.checked_add(Self::data_section_size(db)?).ok_or_else(|| {
                MdfError::BlockSerializationError("VLSD ##SD chain total size overflows the address space".to_string())
            })?;
        }
        let present = || offsets.iter().flatten().copied();
        let (Some(lo), Some(hi)) = (present().min(), present().max()) else {
            return Ok(vec![None; offsets.len()]);
        };
        let prefix_end = hi.checked_add(4).filter(|&e| e <= stream_len).ok_or_else(|| {
            MdfError::BlockSerializationError(format!(
                "VLSD inline offset {hi} leaves no room for a length prefix in the {stream_len}-byte signal-data stream"
            ))
        })?;
        let mut buf = Self::read_vlsd_stream(reader, channel, &frag_starts, lo, prefix_end - lo)?;
        let entry_len = |buf: &[u8], off: u64| -> usize {
            let p = (off - lo) as usize;
            u32::from_le_bytes(buf[p..p + 4].try_into().unwrap()) as usize
        };
        let end = present()
            .map(|off| off + 4 + entry_len(&buf, off) as u64)
            .max()
            .unwrap_or(prefix_end);
        if end > stream_len {
            return Err(MdfError::BlockSerializationError(format!(
                "VLSD entry ending at virtual offset {end} is past the end of the {stream_len}-byte signal-data stream"
            )));
        }
        if end > prefix_end {
            let more = Self::read_vlsd_stream(reader, channel, &frag_starts, prefix_end, end - prefix_end)?;
            buf.extend_from_slice(&more);
        }

        let mut values = Vec::with_capacity(offsets.len());
        for off in &offsets {
            let Some(off) = *off else {
                values.push(None);
                continue;
            };
            // An entry may continue into the next ##SD fragment: `buf` is a
            // contiguous slice of the virtual stream.
            let p = (off - lo) as usize + 4;
            let payload = &buf[p..p + entry_len(&buf, off)];
            values.push(match decode_channel_value(payload, 0, &payload_cb) {
                Some(value) => Some(match conversion {
                    Some(conversion) => conversion.apply_decoded(value, &[])?,
                    None => value,
                }),
                None => None,
            });
        }
        Ok(values)
    }

    /// The (inflated) data section of one `##SD` fragment of a VLSD channel.
    fn read_vlsd_fragment<R: ByteRangeReader<Error = MdfError>>(
        reader: &mut R,
        db: &DataBlockInfo,
    ) -> Result<Vec<u8>, MdfError> {
        if db.is_compressed {
            let raw = reader.read_range(db.file_offset, db.size)?;
            return Ok(Self::inflate_block(&raw, db, &["##SD"], true)?.to_vec());
        }
        reader.read_range(db.file_offset + 24, Self::data_section_size(db)?)
    }

    /// Bytes `[from, from + len)` of a VLSD channel's concatenated
    /// signal-data stream, read from the ##SD fragments they fall in.
    fn read_vlsd_stream<R: ByteRangeReader<Error = MdfError>>(
        reader: &mut R,
        channel: &IndexedChannel,
        frag_starts: &[u64],
        from: u64,
        len: u64,
    ) -> Result<Vec<u8>, MdfError> {
        let to = from + len;
        let mut out = Vec::with_capacity(len as usize);
        // Attempt every fragment's read before failing, so a probing reader
        // records all gaps in one pass.
        let mut first_err = None;
        for (db, &fs) in channel.vlsd_data_blocks.iter().zip(frag_starts) {
            let fe = fs + Self::data_section_size(db)?;
            let (a, b) = (from.max(fs), to.min(fe));
            if a >= b {
                continue;
            }
            if db.is_compressed {
                // Inflate the whole fragment and take the wanted part.
                match Self::read_vlsd_fragment(reader, db) {
                    Ok(data) => out.extend_from_slice(&data[(a - fs) as usize..(b - fs) as usize]),
                    Err(e) if reader.is_probing() => {
                        first_err.get_or_insert(e);
                    }
                    Err(e) => return Err(e),
                }
                continue;
            }
            match reader.read_range(db.file_offset + 24 + (a - fs), b - a) {
                // A custom reader that returns fewer bytes (e.g. clamped at
                // EOF) must surface as an error, not an out-of-bounds slice.
                Ok(bytes) if bytes.len() as u64 != b - a => {
                    return Err(MdfError::TooShortBuffer {
                        actual: bytes.len(),
                        expected: (b - a) as usize,
                        file: file!(),
                        line: line!(),
                    });
                }
                Ok(bytes) => out.extend_from_slice(&bytes),
                Err(e) if reader.is_probing() => {
                    first_err.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(out)
    }

    /// Map VLSD decoded values to `f64`, matching `Channel::values`:
    /// numeric variants convert, everything else (strings, bytes, invalid) is
    /// NaN.
    pub(super) fn vlsd_values_to_f64(values: Vec<Option<DecodedValue>>) -> Vec<f64> {
        values
            .into_iter()
            .map(|v| match v {
                Some(DecodedValue::Float(f)) => f,
                Some(DecodedValue::UnsignedInteger(u)) => u as f64,
                Some(DecodedValue::SignedInteger(i)) => i as f64,
                _ => f64::NAN,
            })
            .collect()
    }

    /// Decode records from a data block slice into values vec.
    /// Shared by both the reader-based and slice-based paths.
    fn decode_records_to_values(
        block_data: &[u8],
        record_size: usize,
        group: &IndexedChannelGroup,
        conversion: Option<&ConversionBlock>,
        temp_cb: &crate::blocks::channel_block::ChannelBlock,
        values: &mut Vec<Option<DecodedValue>>,
    ) -> Result<(), MdfError> {
        if record_size == 0 {
            return Err(MdfError::BlockSerializationError(
                "invalid index: record size is 0".to_string(),
            ));
        }
        // Callers pass whole records (`RecordCarry` reassembles split ones).
        if !block_data.len().is_multiple_of(record_size) {
            return Err(MdfError::BlockSerializationError(format!(
                "internal error: {} bytes are not a whole number of {}-byte records",
                block_data.len(),
                record_size
            )));
        }
        let record_count = block_data.len() / record_size;
        let record_id_len = group.record_id_len as usize;
        let cg_data_bytes = group.record_size;

        for i in 0..record_count {
            let record = &block_data[i * record_size..(i + 1) * record_size];
            if let Some(decoded) = decode_channel_value_with_validity(record, record_id_len, cg_data_bytes, temp_cb) {
                if decoded.is_valid {
                    let final_value = if let Some(conversion) = conversion {
                        conversion.apply_decoded(decoded.value, &[])?
                    } else {
                        decoded.value
                    };
                    values.push(Some(final_value));
                } else {
                    values.push(None);
                }
            } else {
                values.push(None);
            }
        }
        Ok(())
    }

    /// Decode records from a data block as f64 values.
    /// Uses the fast decode_f64_from_record path and applies conversions inline.
    /// For channels without invalidation bytes, skips validity checking entirely.
    fn decode_records_to_f64(
        block_data: &[u8],
        record_size: usize,
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
        conversion: Option<&ConversionBlock>,
        temp_cb: &crate::blocks::channel_block::ChannelBlock,
        linear_coeffs: Option<(f64, f64)>,
        has_conversion: bool,
        values: &mut Vec<f64>,
    ) -> Result<(), MdfError> {
        if record_size == 0 {
            return Err(MdfError::BlockSerializationError(
                "invalid index: record size is 0".to_string(),
            ));
        }
        // Callers pass whole records (`RecordCarry` reassembles split ones).
        if !block_data.len().is_multiple_of(record_size) {
            return Err(MdfError::BlockSerializationError(format!(
                "internal error: {} bytes are not a whole number of {}-byte records",
                block_data.len(),
                record_size
            )));
        }
        let record_count = block_data.len() / record_size;
        let record_id_len = group.record_id_len as usize;
        let cg_data_bytes = group.record_size;
        let has_invalidation = group.stored_invalidation_bytes() > 0;

        // MDF 4.1: cn_flags bit 0 ("all values invalid") applies regardless
        // of whether the group carries invalidation bytes. Short-circuit to
        // NaN for every sample, matching decode_records_to_values.
        if channel.flags & 0x1 != 0 {
            values.extend(std::iter::repeat_n(f64::NAN, record_count));
            return Ok(());
        }

        // Each record is decoded once: straight to f64 (with a linear
        // conversion applied inline), or through `DecodedValue` when a
        // non-linear conversion needs it.
        let valid =
            |record: &[u8]| !has_invalidation || check_value_validity(record, record_id_len, cg_data_bytes, temp_cb);
        let records = block_data.chunks_exact(record_size);
        match (linear_coeffs, conversion.filter(|_| has_conversion)) {
            (Some((a, b)), _) => {
                for record in records {
                    values.push(match valid(record) {
                        true => a + b * decode_f64_from_record(record, record_id_len, temp_cb),
                        false => f64::NAN,
                    });
                }
            }
            (None, Some(conversion)) => {
                for record in records {
                    let value = match valid(record) {
                        true => decode_channel_value(record, record_id_len, temp_cb),
                        false => None,
                    };
                    values.push(match value {
                        Some(value) => match conversion.apply_decoded(value, &[])? {
                            DecodedValue::Float(v) => v,
                            DecodedValue::UnsignedInteger(v) => v as f64,
                            DecodedValue::SignedInteger(v) => v as f64,
                            _ => f64::NAN,
                        },
                        None => f64::NAN,
                    });
                }
            }
            (None, None) => {
                for record in records {
                    values.push(match valid(record) {
                        true => decode_f64_from_record(record, record_id_len, temp_cb),
                        false => f64::NAN,
                    });
                }
            }
        }
        Ok(())
    }

    /// Fast path: read channel values as `Vec<f64>` using a byte range reader.
    ///
    /// This avoids boxing `DecodedValue` enums and applies linear conversions inline.
    /// For channels without invalidation bytes (the common case), validity checking
    /// is skipped entirely. Invalid samples are represented as `f64::NAN`.
    pub(crate) fn read_channel_values_as_f64<R: ByteRangeReader<Error = MdfError>>(
        &self,
        group_index: usize,
        channel_index: usize,
        raw: bool,
        reader: &mut R,
    ) -> Result<Vec<f64>, MdfError> {
        let group = self
            .channel_groups
            .get(group_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid group index".to_string()))?;
        let channel = group
            .channels
            .get(channel_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid channel index".to_string()))?;

        let conversion = self.read_conversion(channel, reader, raw)?;

        if channel.is_virtual() {
            let vals = self.virtual_values(group, 0, self.records(group)?.0, conversion.as_deref())?;
            return Ok(Self::vlsd_values_to_f64(vals));
        }
        if Self::holds_no_records(group) {
            return Ok(Vec::new());
        }
        if channel.channel_type == 1 {
            let vals = self.read_vlsd_channel_values(group, channel, conversion.as_deref(), reader)?;
            return Ok(Self::vlsd_values_to_f64(vals));
        }

        let record_size = Self::checked_record_size(group)?;
        let total_records = Self::whole_read_records(group)?;
        // Cap the pre-allocation: `total_records` derives from index-supplied
        // block sizes, and a forged value must not abort on allocation. The
        // vector still grows as needed; real reads fail earlier at the reader.
        let mut values = Vec::with_capacity(total_records.min(1 << 24));

        let temp_cb = channel.to_decode_only_channel_block();
        let linear_coeffs = Self::get_linear_coeffs(conversion.as_deref());
        let has_conversion = conversion.is_some();

        // Records split between two blocks are reassembled.
        Self::for_each_whole_records(reader, group, |run| {
            Self::decode_records_to_f64(
                run,
                record_size,
                group,
                channel,
                conversion.as_deref(),
                &temp_cb,
                linear_coeffs,
                has_conversion,
                &mut values,
            )
        })?;

        Ok(values)
    }

    /// Zero-copy fast path: read channel values directly from an `&[u8]` mmap slice.
    ///
    /// Avoids all per-block heap allocation by slicing directly into the provided
    /// memory-mapped region. This is the fastest `DecodedValue` read path when the
    /// entire file is already mapped into memory.
    pub(crate) fn read_channel_values_from_slice(
        &self,
        group_index: usize,
        channel_index: usize,
        raw: bool,
        file_data: &[u8],
    ) -> Result<Vec<Option<DecodedValue>>, MdfError> {
        let group = self
            .channel_groups
            .get(group_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid group index".to_string()))?;
        let channel = group
            .channels
            .get(channel_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid channel index".to_string()))?;

        let mut slice_reader = BorrowedSliceReader { data: file_data };
        if group.separate_invalidation() || Self::has_compressed_blocks(group, file_data) {
            return self.read_channel_values(group_index, channel_index, raw, &mut slice_reader);
        }
        let conversion = self.read_conversion(channel, &mut slice_reader, raw)?;

        if channel.is_virtual() {
            return self.virtual_values(group, 0, self.records(group)?.0, conversion.as_deref());
        }
        if Self::holds_no_records(group) {
            return Ok(Vec::new());
        }
        if channel.channel_type == 1 {
            return self.read_vlsd_channel_values(group, channel, conversion.as_deref(), &mut slice_reader);
        }

        let record_size = Self::checked_record_size(group)?;
        let total_records = Self::whole_read_records(group)?;
        // Cap the pre-allocation: `total_records` derives from index-supplied
        // block sizes, and a forged value must not abort on allocation. The
        // vector still grows as needed; real reads fail earlier at the reader.
        let mut values = Vec::with_capacity(total_records.min(1 << 24));
        let temp_cb = channel.to_decode_only_channel_block();

        // Records split between two blocks are reassembled.
        let mut records = RecordCarry::new(record_size);
        for data_block in &group.data_blocks {
            let block_data = Self::slice_data_block(file_data, data_block, BlockCheck::data(group))?;
            records.feed(block_data, |run| {
                Self::decode_records_to_values(run, record_size, group, conversion.as_deref(), &temp_cb, &mut values)
            })?;
        }

        Ok(values)
    }

    /// Zero-copy fast path: read channel values as `Vec<f64>` directly from an `&[u8]` mmap slice.
    ///
    /// Combines zero-copy slice access with the f64 fast decode path. No per-block
    /// allocation, no `DecodedValue` enum boxing. This is the fastest possible read
    /// path. Invalid or undecodable samples are `f64::NAN`.
    pub(crate) fn read_channel_values_from_slice_as_f64(
        &self,
        group_index: usize,
        channel_index: usize,
        raw: bool,
        file_data: &[u8],
    ) -> Result<Vec<f64>, MdfError> {
        let group = self
            .channel_groups
            .get(group_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid group index".to_string()))?;
        let channel = group
            .channels
            .get(channel_index)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid channel index".to_string()))?;

        let mut slice_reader = BorrowedSliceReader { data: file_data };
        if group.separate_invalidation() || Self::has_compressed_blocks(group, file_data) {
            return self.read_channel_values_as_f64(group_index, channel_index, raw, &mut slice_reader);
        }
        let conversion = self.read_conversion(channel, &mut slice_reader, raw)?;

        if channel.is_virtual() {
            let vals = self.virtual_values(group, 0, self.records(group)?.0, conversion.as_deref())?;
            return Ok(Self::vlsd_values_to_f64(vals));
        }
        if Self::holds_no_records(group) {
            return Ok(Vec::new());
        }
        if channel.channel_type == 1 {
            let vals = self.read_vlsd_channel_values(group, channel, conversion.as_deref(), &mut slice_reader)?;
            return Ok(Self::vlsd_values_to_f64(vals));
        }

        let record_size = Self::checked_record_size(group)?;
        let total_records = Self::whole_read_records(group)?;
        // Cap the pre-allocation: `total_records` derives from index-supplied
        // block sizes, and a forged value must not abort on allocation. The
        // vector still grows as needed; real reads fail earlier at the reader.
        let mut values = Vec::with_capacity(total_records.min(1 << 24));
        let temp_cb = channel.to_decode_only_channel_block();
        let linear_coeffs = Self::get_linear_coeffs(conversion.as_deref());
        let has_conversion = conversion.is_some();

        // Records split between two blocks are reassembled.
        let mut records = RecordCarry::new(record_size);
        for data_block in &group.data_blocks {
            let block_data = Self::slice_data_block(file_data, data_block, BlockCheck::data(group))?;
            records.feed(block_data, |run| {
                Self::decode_records_to_f64(
                    run,
                    record_size,
                    group,
                    channel,
                    conversion.as_deref(),
                    &temp_cb,
                    linear_coeffs,
                    has_conversion,
                    &mut values,
                )
            })?;
        }

        Ok(values)
    }
}
