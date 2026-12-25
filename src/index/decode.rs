//! Decoding records and signal data into values.

use super::sections::BlockCheck;
use super::{DataBlockInfo, IndexedChannel, IndexedChannelGroup, MdfIndex};
use crate::blocks::common::{BlockHeader, BlockParse};
use crate::blocks::conversion::ConversionBlock;
use crate::error::MdfError;
use crate::io::ByteRangeReader;
use crate::parsing::record_decoder::{RecordDecoder, RecordParts, Sample};
use crate::parsing::record_stream::{MAX_UNBACKED_RECORDS, unbacked_records_error};
use crate::value::DecodedValue;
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
        if channel.is_vlsd() {
            return Err(MdfError::Unsupported(format!(
                "byte ranges cannot represent offset-indirected VLSD channel '{}'; \
                 use read()/values() instead",
                channel.name.as_deref().unwrap_or("<unnamed>")
            )));
        }
        Ok(())
    }

    /// The decoder of `channel`, a channel of `group`.
    fn decoder<'c>(
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
        conversion: Option<Cow<'c, ConversionBlock>>,
    ) -> RecordDecoder<'c> {
        let mut block = channel.to_decode_only_channel_block();
        if channel.is_vlsd() {
            block.data = 1; // Marks the values as entries of signal data.
        }
        let parts = RecordParts {
            id: group.record_id_len as usize,
            data: group.record_size,
            invalidation: group.stored_invalidation_bytes() as usize,
        };
        RecordDecoder::new(Cow::Owned(block), parts, conversion)
    }

    /// All samples of the channel at `(g, c)`.
    pub(crate) fn read_samples<T: Sample, R: ByteRangeReader<Error = MdfError>>(
        &self,
        g: usize,
        c: usize,
        raw: bool,
        reader: &mut R,
    ) -> Result<Vec<T>, MdfError> {
        let (group, channel) = self.group_and_channel(g, c)?;
        let decoder = Self::decoder(group, channel, self.read_conversion(channel, reader, raw)?);
        if channel.is_virtual() || !Self::stores_records(group) {
            return self.unstored_samples(group, &decoder, 0, self.records(group)?);
        }
        if Self::holds_no_records(group) {
            return Ok(Vec::new());
        }
        if channel.is_vlsd() {
            return Self::vlsd_samples(group, channel, &decoder, reader);
        }
        // Cap the pre-allocation: the number of records derives from sizes in
        // the index, and a forged one must not abort. The reads fail then.
        let mut samples = Vec::with_capacity(Self::whole_read_records(group)?.min(1 << 24));
        Self::for_each_whole_records(reader, group, |run| decoder.decode_run(run, &mut samples))?;
        Ok(samples)
    }

    /// Whether all samples of the channel at `(g, c)` are in the group's
    /// records, and there are any.
    pub(super) fn is_in_records(&self, g: usize, c: usize) -> bool {
        let group = &self.channel_groups[g];
        let channel = &group.channels[c];
        !channel.is_virtual() && !channel.is_vlsd() && Self::stores_records(group) && !Self::holds_no_records(group)
    }

    /// [`read_samples`](Self::read_samples) of several `channels` of group `g`
    /// and of its time axis `master`, in one pass over the records.
    #[allow(clippy::type_complexity)]
    pub(super) fn read_together<R: ByteRangeReader<Error = MdfError>>(
        &self,
        g: usize,
        channels: &[usize],
        master: Option<usize>,
        raw: bool,
        reader: &mut R,
    ) -> Result<(Vec<Vec<Option<DecodedValue>>>, Vec<f64>), MdfError> {
        let group = &self.channel_groups[g];
        let mut decoder = |c: usize, raw: bool| {
            let channel = &group.channels[c];
            Ok::<_, MdfError>(Self::decoder(
                group,
                channel,
                self.read_conversion(channel, reader, raw)?,
            ))
        };
        let decoders = channels
            .iter()
            .map(|&c| decoder(c, raw))
            .collect::<Result<Vec<_>, _>>()?;
        let axis = master.map(|m| decoder(m, false)).transpose()?;
        let records = Self::whole_read_records(group)?.min(1 << 24);
        let mut values: Vec<Vec<_>> = channels.iter().map(|_| Vec::with_capacity(records)).collect();
        let mut times = Vec::with_capacity(if axis.is_some() { records } else { 0 });
        Self::for_each_whole_records(reader, group, |run| {
            for (decoder, values) in decoders.iter().zip(&mut values) {
                decoder.decode_run(run, values)?;
            }
            axis.as_ref().map_or(Ok(()), |axis| axis.decode_run(run, &mut times))
        })?;
        Ok((values, times))
    }

    /// The samples of records `[start, start + count)` of the channel at
    /// `(g, c)`. Only the window's bytes are read: one range per run of
    /// adjacent data blocks it touches, plus a block header, which is
    /// verified.
    pub(crate) fn read_window<T: Sample, R: ByteRangeReader<Error = MdfError>>(
        &self,
        g: usize,
        c: usize,
        (start, count): (u64, u64),
        raw: bool,
        reader: &mut R,
    ) -> Result<Vec<T>, MdfError> {
        let (group, channel) = self.group_and_channel(g, c)?;
        self.check_window(group, start, count)?;
        let decoder = Self::decoder(group, channel, self.read_conversion(channel, reader, raw)?);
        self.window_samples(group, channel, &decoder, start, count, reader)
    }

    fn window_samples<T: Sample, R: ByteRangeReader<Error = MdfError>>(
        &self,
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
        decoder: &RecordDecoder<'_>,
        start: u64,
        count: u64,
        reader: &mut R,
    ) -> Result<Vec<T>, MdfError> {
        if channel.is_virtual() || !Self::stores_records(group) {
            return self.unstored_samples(group, decoder, start, count);
        }
        if Self::holds_no_records(group) {
            return Ok(Vec::new());
        }
        if channel.is_vlsd() {
            return Self::vlsd_window_samples(group, channel, decoder, start, count, reader);
        }
        let mut samples = Vec::with_capacity((count as usize).min(1 << 24));
        Self::for_each_window_records(reader, group, start, count, |run| decoder.decode_run(run, &mut samples))?;
        Ok(samples)
    }

    /// Samples of records `[start, start + count)` that need no data: those of
    /// a virtual channel (`cn_type` 3/6), whose raw value is the record index
    /// (MDF 4.1 §6.6.3), or of any channel in a group whose records have no
    /// bytes.
    fn unstored_samples<T: Sample>(
        &self,
        group: &IndexedChannelGroup,
        decoder: &RecordDecoder<'_>,
        start: u64,
        count: u64,
    ) -> Result<Vec<T>, MdfError> {
        if count > MAX_UNBACKED_RECORDS && !self.records_confirmed(group)? {
            return Err(unbacked_records_error(count));
        }
        let mut samples = Vec::with_capacity((count as usize).min(1 << 24));
        decoder.decode_positions(start..start + count, &mut samples)?;
        Ok(samples)
    }

    /// The times of records `[axis.len(), records)` of the virtual time axis
    /// at `(g, c)`, appended to `axis`.
    pub(super) fn extend_virtual_axis<R: ByteRangeReader<Error = MdfError>>(
        &self,
        (g, c): (usize, usize),
        axis: &mut Vec<f64>,
        records: u64,
        reader: &mut R,
    ) -> Result<(), MdfError> {
        let (group, channel) = self.group_and_channel(g, c)?;
        let decoder = Self::decoder(group, channel, self.read_conversion(channel, reader, false)?);
        decoder.decode_positions(axis.len() as u64..records, axis)
    }

    /// The times of single records of the time axis at `(g, c)`, for a search.
    pub(super) fn time_of<'c, R: ByteRangeReader<Error = MdfError>>(
        &'c self,
        g: usize,
        c: usize,
        reader: &'c mut R,
    ) -> Result<impl FnMut(u64) -> Result<f64, MdfError> + 'c, MdfError> {
        let (group, channel) = self.group_and_channel(g, c)?;
        let decoder = Self::decoder(group, channel, self.resolve_conversion(channel, reader)?).ignoring_validity();
        Ok(move |record| {
            let time = self.window_samples(group, channel, &decoder, record, 1, reader)?;
            Ok(time.first().copied().unwrap_or(f64::NAN))
        })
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
            .ok_or_else(|| MdfError::InvalidArgument("Invalid channel index".to_string()))?;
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
        let mut reader = crate::fragments::RecordingRangeReader::new(store, false, self.file_size);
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

    /// All samples of a VLSD channel (channel type 1).
    ///
    /// The channel's fixed record field holds an 8-byte little-endian virtual
    /// offset into the concatenation of the `##SD` fragments' data sections;
    /// at that offset lives one `[u32 length][payload]` entry. There is one
    /// sample per record, so [`Signal`](crate::Signal) timestamps stay
    /// aligned.
    fn vlsd_samples<T: Sample, R: ByteRangeReader<Error = MdfError>>(
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
        decoder: &RecordDecoder<'_>,
        reader: &mut R,
    ) -> Result<Vec<T>, MdfError> {
        Self::check_vlsd_readable(channel)?;
        // The SD fragments' data sections form one virtual stream (an entry
        // may continue from one fragment into the next).
        let mut stream: Vec<u8> = Vec::new();
        let mut first_err = None;
        for db in &channel.vlsd_data_blocks {
            match Self::read_vlsd_fragment(reader, db) {
                Ok(data) => stream.extend_from_slice(&data),
                // Ask for the other fragments too, so that a probing reader
                // records all gaps in one pass.
                Err(e) if reader.is_probing() => {
                    first_err.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
        }
        if let Some(e) = first_err {
            Self::for_each_whole_records(reader, group, |_| Ok(()))?;
            return Err(e);
        }
        let record_size = Self::checked_record_size(group)?;
        let mut samples = Vec::with_capacity(Self::whole_read_records(group)?.min(1 << 24));
        Self::for_each_whole_records(reader, group, |run| {
            for record in run.chunks_exact(record_size) {
                samples.push(match decoder.entry_offset(record)? {
                    Some(offset) => decoder.decode_entry(Self::vlsd_entry(&stream, offset)?)?,
                    None => T::from_value(None),
                });
            }
            Ok(())
        })?;
        Ok(samples)
    }

    /// The payload of the entry at `offset` of a signal-data stream.
    fn vlsd_entry(stream: &[u8], offset: u64) -> Result<&[u8], MdfError> {
        let entry = usize::try_from(offset).ok().and_then(|at| stream.get(at..));
        let Some((len, rest)) = entry.and_then(<[u8]>::split_first_chunk) else {
            return Err(MdfError::InvalidFile(format!(
                "VLSD entry at virtual offset {offset} is truncated: no room for its length prefix \
                 in the {}-byte signal-data stream",
                stream.len()
            )));
        };
        let len = u32::from_le_bytes(*len);
        rest.get(..len as usize).ok_or_else(|| {
            MdfError::InvalidFile(format!(
                "VLSD entry at virtual offset {offset} declares length {len} which runs past the end \
                 of the {}-byte signal-data stream",
                stream.len()
            ))
        })
    }

    /// Refuse VLSD channels the index reader cannot decode (missing signal
    /// data). The offset field is checked per valid record, as `Mdf` does.
    fn check_vlsd_readable(channel: &IndexedChannel) -> Result<(), MdfError> {
        if channel.vlsd_data_blocks.is_empty() {
            return Err(MdfError::InvalidIndex(format!(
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
    fn vlsd_window_samples<T: Sample, R: ByteRangeReader<Error = MdfError>>(
        group: &IndexedChannelGroup,
        channel: &IndexedChannel,
        decoder: &RecordDecoder<'_>,
        start: u64,
        count: u64,
        reader: &mut R,
    ) -> Result<Vec<T>, MdfError> {
        Self::check_vlsd_readable(channel)?;
        let record_size = Self::checked_record_size(group)?;
        // Inline offsets of the window's records (None = invalid sample).
        let mut offsets: Vec<Option<u64>> = Vec::with_capacity((count as usize).min(1 << 24));
        Self::for_each_window_records(reader, group, start, count, |run| {
            for record in run.chunks_exact(record_size) {
                offsets.push(decoder.entry_offset(record)?);
            }
            Ok(())
        })?;

        // Virtual start of each ##SD fragment in the concatenated stream.
        let mut frag_starts = Vec::with_capacity(channel.vlsd_data_blocks.len());
        let mut stream_len = 0u64;
        for db in &channel.vlsd_data_blocks {
            frag_starts.push(stream_len);
            stream_len = stream_len.checked_add(Self::data_section_size(db)?).ok_or_else(|| {
                MdfError::InvalidFile("VLSD ##SD chain total size overflows the address space".to_string())
            })?;
        }
        let present = || offsets.iter().flatten().copied();
        let (Some(lo), Some(hi)) = (present().min(), present().max()) else {
            return Ok(offsets.iter().map(|_| T::from_value(None)).collect());
        };
        let prefix_end = hi.checked_add(4).filter(|&e| e <= stream_len).ok_or_else(|| {
            MdfError::InvalidFile(format!(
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
            return Err(MdfError::InvalidFile(format!(
                "VLSD entry ending at virtual offset {end} is past the end of the {stream_len}-byte signal-data stream"
            )));
        }
        if end > prefix_end {
            let more = Self::read_vlsd_stream(reader, channel, &frag_starts, prefix_end, end - prefix_end)?;
            buf.extend_from_slice(&more);
        }

        // `buf` is a contiguous slice of the virtual stream, so it does not
        // matter that an entry may continue into the next ##SD fragment.
        offsets
            .iter()
            .map(|offset| match offset {
                Some(offset) => decoder.decode_entry(Self::vlsd_entry(&buf, offset - lo)?),
                None => Ok(T::from_value(None)),
            })
            .collect()
    }

    /// The (inflated) data section of one `##SD` fragment of a VLSD channel.
    fn read_vlsd_fragment<R: ByteRangeReader<Error = MdfError>>(
        reader: &mut R,
        db: &DataBlockInfo,
    ) -> Result<Vec<u8>, MdfError> {
        if db.is_compressed {
            let raw = reader.read_range_cow(db.file_offset, db.size)?;
            return Ok(Self::inflate_block(&raw, db, BlockCheck::SD)?.to_vec());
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
        let mut out = Vec::with_capacity((len as usize).min(1 << 24));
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
}
