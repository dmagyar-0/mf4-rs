// Handling of DT blocks and record writing
use super::*;
use crate::blocks::common::{BlockHeader, DataType};
use crate::blocks::data_list_block::DataListBlock;
use crate::parsing::decoder::DecodedValue;
use std::io::Write;

/// Column data for use with [`MdfWriter::write_columns`].
///
/// Each variant holds a slice of typed values for a single channel. All
/// columns passed to `write_columns` must have the same length (number of
/// records). The encoder for each channel must match the corresponding
/// `ColumnData` variant.
#[derive(Clone, Copy)]
pub enum ColumnData<'a> {
    /// 64-bit IEEE 754 float values.
    F64(&'a [f64]),
    /// 32-bit IEEE 754 float values.
    F32(&'a [f32]),
    /// Unsigned 64-bit integer values.
    U64(&'a [u64]),
    /// Signed 64-bit integer values.
    I64(&'a [i64]),
}

impl std::fmt::Debug for ColumnData<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ColumnData({} {} values)", self.len(), self.kind())
    }
}

impl ColumnData<'_> {
    fn len(&self) -> usize {
        match self {
            ColumnData::F64(values) => values.len(),
            ColumnData::F32(values) => values.len(),
            ColumnData::U64(values) => values.len(),
            ColumnData::I64(values) => values.len(),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            ColumnData::F64(_) => "64-bit float",
            ColumnData::F32(_) => "32-bit float",
            ColumnData::U64(_) => "unsigned 64-bit integer",
            ColumnData::I64(_) => "signed 64-bit integer",
        }
    }
}

pub(super) enum ChannelEncoder {
    UInt {
        offset: usize,
        bytes: usize,
        bits: u32,
    },
    Int {
        offset: usize,
        bytes: usize,
        bits: u32,
    },
    F32 {
        offset: usize,
    },
    F64 {
        offset: usize,
    },
    Bytes {
        offset: usize,
        bytes: usize,
    },
    /// VLSD channel: writes a 64-bit running offset into the DT record at
    /// `offset`, and appends `[u32 length][payload]` to
    /// `OpenDataBlock::vlsd_payloads[channel_index]`. Encoded by
    /// `encode_record_values` (`encode()` cannot reach the payload buffer).
    VlsdOffset {
        offset: usize,
        channel_index: usize,
    },
    Skip,
}

impl ChannelEncoder {
    /// Human-readable encoder kind, used in type-mismatch error messages.
    fn kind(&self) -> &'static str {
        match self {
            ChannelEncoder::UInt { .. } => "unsigned integer",
            ChannelEncoder::Int { .. } => "signed integer",
            ChannelEncoder::F32 { .. } => "32-bit float",
            ChannelEncoder::F64 { .. } => "64-bit float",
            ChannelEncoder::Bytes { .. } => "byte array",
            ChannelEncoder::VlsdOffset { .. } => "VLSD",
            ChannelEncoder::Skip => "unsupported (no encoder)",
        }
    }

    fn encode(&self, buf: &mut [u8], value: &DecodedValue) -> Result<(), MdfError> {
        match (self, value) {
            (ChannelEncoder::UInt { offset, bytes, bits }, DecodedValue::UnsignedInteger(v)) => {
                check_unsigned_fits(*v, *bits)?;
                let b = v.to_le_bytes();
                buf[*offset..*offset + *bytes].copy_from_slice(&b[..*bytes]);
                Ok(())
            }
            // Signed values are accepted into unsigned channels only when
            // non-negative; a negative value cannot be represented.
            (ChannelEncoder::UInt { offset, bytes, bits }, DecodedValue::SignedInteger(v)) => {
                if *v < 0 {
                    return Err(MdfError::InvalidArgument(format!(
                        "cannot encode negative value {} into an unsigned integer channel",
                        v
                    )));
                }
                check_unsigned_fits(*v as u64, *bits)?;
                let b = (*v as u64).to_le_bytes();
                buf[*offset..*offset + *bytes].copy_from_slice(&b[..*bytes]);
                Ok(())
            }
            (ChannelEncoder::Int { offset, bytes, bits }, DecodedValue::SignedInteger(v)) => {
                check_signed_fits(*v, *bits)?;
                let b = v.to_le_bytes();
                buf[*offset..*offset + *bytes].copy_from_slice(&b[..*bytes]);
                Ok(())
            }
            // Unsigned values are accepted into signed channels only when they
            // fit in the signed range.
            (ChannelEncoder::Int { offset, bytes, bits }, DecodedValue::UnsignedInteger(v)) => {
                if *v > i64::MAX as u64 {
                    return Err(MdfError::InvalidArgument(format!(
                        "cannot encode unsigned value {} into a signed integer channel (out of range)",
                        v
                    )));
                }
                check_signed_fits(*v as i64, *bits)?;
                let b = (*v as i64).to_le_bytes();
                buf[*offset..*offset + *bytes].copy_from_slice(&b[..*bytes]);
                Ok(())
            }
            (ChannelEncoder::F32 { offset }, DecodedValue::Float(v)) => {
                buf[*offset..*offset + 4].copy_from_slice(&(*v as f32).to_le_bytes());
                Ok(())
            }
            (ChannelEncoder::F64 { offset }, DecodedValue::Float(v)) => {
                buf[*offset..*offset + 8].copy_from_slice(&v.to_le_bytes());
                Ok(())
            }
            (ChannelEncoder::Bytes { offset, bytes }, DecodedValue::ByteArray(data))
            | (ChannelEncoder::Bytes { offset, bytes }, DecodedValue::MimeSample(data))
            | (ChannelEncoder::Bytes { offset, bytes }, DecodedValue::MimeStream(data)) => {
                if data.len() > *bytes {
                    return Err(MdfError::InvalidArgument(format!(
                        "a value of {} bytes does not fit a channel of {bytes} bytes",
                        data.len()
                    )));
                }
                let (value, rest) = buf[*offset..*offset + *bytes].split_at_mut(data.len());
                value.copy_from_slice(data);
                rest.fill(0);
                Ok(())
            }
            (enc, val) => Err(MdfError::InvalidArgument(format!(
                "value {:?} does not match channel encoder type ({})",
                val,
                enc.kind()
            ))),
        }
    }

    /// The encoder of the channel at `index` of its group.
    fn new(channel: &ChannelBlock, index: usize, record_id_len: u8) -> Result<Self, MdfError> {
        let offset = record_id_len as usize + channel.byte_offset as usize;
        let bits = channel.bit_count;
        let bytes = bits.div_ceil(8) as usize;
        // A channel_type of 1 alone marks a VLSD channel, whatever its data link.
        if channel.channel_type == 1 {
            return Ok(ChannelEncoder::VlsdOffset {
                offset,
                channel_index: index,
            });
        }
        Ok(match channel.data_type {
            DataType::UnsignedIntegerLE | DataType::SignedIntegerLE if bits == 0 || bits > 64 => {
                return Err(MdfError::InvalidArgument(format!(
                    "integer channel '{}' has an unsupported width of {bits} bits",
                    channel.name.as_deref().unwrap_or_default(),
                )));
            }
            DataType::UnsignedIntegerLE => ChannelEncoder::UInt { offset, bytes, bits },
            DataType::SignedIntegerLE => ChannelEncoder::Int { offset, bytes, bits },
            DataType::FloatLE if bits == 32 => ChannelEncoder::F32 { offset },
            DataType::FloatLE => ChannelEncoder::F64 { offset },
            DataType::ByteArray | DataType::MimeSample | DataType::MimeStream => {
                ChannelEncoder::Bytes { offset, bytes }
            }
            _ => ChannelEncoder::Skip,
        })
    }
}

/// Error unless `v` fits an unsigned field of `bits` bits.
fn check_unsigned_fits(v: u64, bits: u32) -> Result<(), MdfError> {
    if bits < 64 && v >> bits != 0 {
        return Err(MdfError::InvalidArgument(format!(
            "value {v} does not fit a {bits}-bit unsigned integer channel"
        )));
    }
    Ok(())
}

/// Error unless `v` fits a signed (two's complement) field of `bits` bits.
fn check_signed_fits(v: i64, bits: u32) -> Result<(), MdfError> {
    if (1..64).contains(&bits) {
        let shift = 64 - bits;
        if (v << shift) >> shift != v {
            return Err(MdfError::InvalidArgument(format!(
                "value {v} does not fit a {bits}-bit signed integer channel"
            )));
        }
    }
    Ok(())
}

/// Encode text for a variable-length channel in the channel's own encoding.
fn encode_text(text: &str, data_type: &DataType) -> Result<Vec<u8>, MdfError> {
    match data_type {
        DataType::StringLatin1 => text
            .chars()
            .map(|c| {
                u8::try_from(c as u32).map_err(|_| {
                    MdfError::InvalidArgument(format!("character {c:?} cannot be written to a StringLatin1 channel"))
                })
            })
            .collect(),
        DataType::StringUtf16LE => Ok(text.encode_utf16().flat_map(u16::to_le_bytes).collect()),
        DataType::StringUtf16BE => Ok(text.encode_utf16().flat_map(u16::to_be_bytes).collect()),
        _ => Ok(text.as_bytes().to_vec()),
    }
}

const MAX_DT_BLOCK_SIZE: usize = 4 * 1024 * 1024;

/// Bytes of a block header, which is all of a `##DT` block but its records.
const HEADER_LEN: usize = 24;

impl OpenDataBlock {
    /// Records the current `##DT` block can still take. A block takes at least
    /// one, so a record larger than [`MAX_DT_BLOCK_SIZE`] gets its own.
    fn room(&self) -> usize {
        if self.record_size == 0 {
            return usize::MAX;
        }
        let capacity = ((MAX_DT_BLOCK_SIZE - HEADER_LEN) / self.record_size).max(1);
        capacity.saturating_sub(self.record_count as usize)
    }

    /// Records the current `##DT` block can still take when the next byte goes
    /// to `offset`: none if another group's records or another block follow it.
    fn room_at(&self, offset: u64) -> usize {
        if self.record_size != 0 && self.start_pos + self.block_len() != offset {
            return 0;
        }
        self.room()
    }

    /// Bytes of the current `##DT` block.
    fn block_len(&self) -> u64 {
        HEADER_LEN as u64 + self.record_size as u64 * self.record_count
    }

    fn check_count(&self, count: usize) -> Result<(), MdfError> {
        if count != self.encoders.len() {
            return Err(MdfError::InvalidArgument(format!(
                "value count mismatch: expected {} values for this group, got {count}",
                self.encoders.len()
            )));
        }
        Ok(())
    }

    /// Refuse the group unless every channel is written by an encoder that
    /// `usable` accepts.
    fn check_encoders(&self, usable: fn(&ChannelEncoder) -> bool, expected: &str) -> Result<(), MdfError> {
        if !self.encoders.iter().all(usable) {
            return Err(MdfError::InvalidArgument(format!("channel types not {expected}")));
        }
        Ok(())
    }
}

/// Encode a record, handling VLSD channels by appending payloads to the
/// per-channel buffers in `dt.vlsd_payloads` and writing the running offset
/// into `dt.record_buf`. Non-VLSD channels are encoded in-place via
/// `ChannelEncoder::encode`.
///
/// All or nothing: if any value is refused, the payloads appended for earlier
/// VLSD channels of the same record are rolled back, so a refused record
/// leaves no trace in the `##SD` streams.
fn encode_record(dt: &mut OpenDataBlock, values: &[DecodedValue]) -> Result<(), MdfError> {
    if dt.vlsd_marks.is_empty() {
        return encode_record_values(dt, values);
    }
    for (mark, payload) in dt.vlsd_marks.iter_mut().zip(dt.vlsd_payloads.iter().flatten()) {
        *mark = payload.len();
    }
    let result = encode_record_values(dt, values);
    if result.is_err() {
        for (mark, payload) in dt.vlsd_marks.iter().zip(dt.vlsd_payloads.iter_mut().flatten()) {
            payload.truncate(*mark);
        }
    }
    result
}

fn encode_record_u64(dt: &mut OpenDataBlock, values: &[u64]) -> Result<(), MdfError> {
    for (encoder, &value) in dt.encoders.iter().zip(values) {
        if let ChannelEncoder::UInt { offset, bytes, bits } = encoder {
            check_unsigned_fits(value, *bits)?;
            dt.record_buf[*offset..*offset + *bytes].copy_from_slice(&value.to_le_bytes()[..*bytes]);
        }
    }
    Ok(())
}

fn encode_record_f64(dt: &mut OpenDataBlock, values: &[f64]) -> Result<(), MdfError> {
    for (encoder, &value) in dt.encoders.iter().zip(values) {
        match encoder {
            ChannelEncoder::F64 { offset } => {
                dt.record_buf[*offset..*offset + 8].copy_from_slice(&value.to_le_bytes());
            }
            ChannelEncoder::F32 { offset } => {
                dt.record_buf[*offset..*offset + 4].copy_from_slice(&(value as f32).to_le_bytes());
            }
            _ => {}
        }
    }
    Ok(())
}

/// Store a column's values at `offset` in each record of `records`, `N` bytes
/// of `to_bytes(value)` each.
fn store_column<T: Copy, const N: usize, const M: usize>(
    records: &mut [u8],
    record_size: usize,
    offset: usize,
    values: &[T],
    to_bytes: fn(T) -> [u8; M],
) {
    for (record, &value) in records.chunks_exact_mut(record_size).zip(values) {
        record[offset..offset + N].copy_from_slice(&to_bytes(value)[..N]);
    }
}

/// [`store_column`] for integers, whose width is the channel's.
fn store_integers<T: Copy>(
    records: &mut [u8],
    record_size: usize,
    (offset, bytes): (usize, usize),
    values: &[T],
    to_bytes: fn(T) -> [u8; 8],
) {
    match bytes {
        8 => store_column::<T, 8, 8>(records, record_size, offset, values, to_bytes),
        4 => store_column::<T, 4, 8>(records, record_size, offset, values, to_bytes),
        2 => store_column::<T, 2, 8>(records, record_size, offset, values, to_bytes),
        1 => store_column::<T, 1, 8>(records, record_size, offset, values, to_bytes),
        _ => {
            for (record, &value) in records.chunks_exact_mut(record_size).zip(values) {
                record[offset..offset + bytes].copy_from_slice(&to_bytes(value)[..bytes]);
            }
        }
    }
}

fn encode_record_values(dt: &mut OpenDataBlock, values: &[DecodedValue]) -> Result<(), MdfError> {
    for (i, val) in values.iter().enumerate() {
        match &dt.encoders[i] {
            ChannelEncoder::VlsdOffset { offset, channel_index } => {
                let off = *offset;
                let ch_idx = *channel_index;
                let encoded;
                let bytes: &[u8] = match val {
                    DecodedValue::ByteArray(b) | DecodedValue::MimeSample(b) | DecodedValue::MimeStream(b) => {
                        b.as_slice()
                    }
                    DecodedValue::String(s) => {
                        encoded = encode_text(s, &dt.channels[i].data_type)?;
                        &encoded
                    }
                    other => {
                        return Err(MdfError::InvalidArgument(format!(
                            "value {:?} cannot be written to a VLSD channel (expected String or ByteArray)",
                            other
                        )));
                    }
                };
                let length = super::vlsd::entry_length(bytes)?;
                let buf = dt.vlsd_payloads[ch_idx]
                    .as_mut()
                    .expect("VLSD encoder requires payload buffer");
                let cur = buf.len() as u64;
                dt.record_buf[off..off + 8].copy_from_slice(&cur.to_le_bytes());
                buf.extend_from_slice(&length);
                buf.extend_from_slice(bytes);
            }
            enc => enc.encode(&mut dt.record_buf, val)?,
        }
    }
    Ok(())
}

impl MdfWriter {
    /// Start writing a DTBLOCK for the given data group.
    pub fn start_data_block_with(
        &mut self,
        dg_id: &str,
        cg_id: &str,
        record_id_len: u8,
        channels: &[ChannelBlock],
    ) -> Result<(), MdfError> {
        self.check_not_started(cg_id)?;

        // Validate the channel layout before writing anything to the file so
        // an error leaves the writer state untouched. The encoder-based write
        // path only supports little-endian integer/float types, byte arrays
        // and VLSD channels; everything else used to be silently written as
        // zeros (see FINDINGS A7/A10/D3).
        for (i, ch) in channels.iter().enumerate() {
            let name = ch.name.clone().unwrap_or_else(|| format!("channel #{}", i));
            if ch.bit_offset != 0 {
                return Err(MdfError::Unsupported(format!(
                    "channel '{}' has bit_offset {} — the writer does not support bit-shifted encoding",
                    name, ch.bit_offset
                )));
            }
            // VLSD channels carry a u64 offset slot; the payload data type is
            // free-form.
            if ch.channel_type == 1 {
                continue;
            }
            match ch.data_type {
                DataType::UnsignedIntegerLE
                | DataType::SignedIntegerLE
                | DataType::ByteArray
                | DataType::MimeSample
                | DataType::MimeStream => {}
                DataType::FloatLE => {
                    if ch.bit_count != 32 && ch.bit_count != 64 {
                        return Err(MdfError::InvalidArgument(format!(
                            "channel '{}' has FloatLE bit_count {} — only 32 or 64 are supported",
                            name, ch.bit_count
                        )));
                    }
                }
                ref other => {
                    return Err(MdfError::Unsupported(format!(
                        "channel '{}' has data type {:?} which the record encoder cannot write \
                         (fixed-length string, big-endian, CANopen and complex types are unsupported); \
                         use a VLSD channel for strings or start_data_block_for_cg_raw for raw copies",
                        name, other
                    )));
                }
            }
        }

        let mut record_bytes = 0usize;
        for ch in channels {
            let byte_end = ch.byte_offset as usize + (ch.bit_offset as usize + ch.bit_count as usize).div_ceil(8);
            record_bytes = record_bytes.max(byte_end);
        }
        // Records must include the channel group's invalidation bytes
        // (zero-filled), otherwise the declared record stride
        // (samples_byte_nr + invalidation_bytes_nr) would not match the
        // written stride.
        let invalidation_bytes = self.cg_inval_bytes.get(cg_id).copied().unwrap_or(0) as usize;

        let mut encoders = Vec::with_capacity(channels.len());
        for (i, channel) in channels.iter().enumerate() {
            encoders.push(ChannelEncoder::new(channel, i, record_id_len)?);
        }
        let is_vlsd = |channel: &ChannelBlock| channel.channel_type == 1;
        let ids = self.cg_channel_ids.get(cg_id).map(Vec::as_slice).unwrap_or_default();
        let vlsd_channel_ids = (channels.iter().enumerate())
            .map(|(i, channel)| if is_vlsd(channel) { ids.get(i).cloned() } else { None })
            .collect();

        let data_bytes = u32::try_from(record_bytes).map_err(|_| {
            MdfError::InvalidArgument(format!("a record of {record_bytes} bytes is too large for the format"))
        })?;
        let block = self.open_block(dg_id, cg_id, record_id_len, data_bytes, invalidation_bytes as u32)?;
        self.open_dts.insert(
            cg_id.to_string(),
            OpenDataBlock {
                channels: channels.to_vec(),
                record_buf: vec![0u8; block.record_size],
                encoders,
                vlsd_payloads: channels.iter().map(|c| is_vlsd(c).then(Vec::new)).collect(),
                vlsd_marks: vec![0; channels.iter().filter(|c| is_vlsd(c)).count()],
                vlsd_channel_ids,
                ..block
            },
        );
        Ok(())
    }

    /// Write the header of a group's first `##DT` block, link it, and set the
    /// group's record layout. The returned block has no channels yet.
    fn open_block(
        &mut self,
        dg_id: &str,
        cg_id: &str,
        record_id_len: u8,
        data_bytes: u32,
        invalidation_bytes: u32,
    ) -> Result<OpenDataBlock, MdfError> {
        let (dt_id, position) = self.write_dt_header()?;
        self.update_block_link(dg_id, 40, &dt_id)?;
        self.update_block_u8(dg_id, 56, record_id_len)?;
        // cg_data_bytes and cg_inval_bytes.
        self.update_block_u32(cg_id, 96, data_bytes)?;
        self.update_block_u32(cg_id, 100, invalidation_bytes)?;
        self.started_groups.insert(cg_id.to_string(), data_bytes);
        Ok(OpenDataBlock {
            dg_id: dg_id.to_string(),
            start_pos: position,
            record_size: record_id_len as usize + data_bytes as usize + invalidation_bytes as usize,
            record_count: 0,
            total_record_count: 0,
            channels: Vec::new(),
            dt_positions: vec![position],
            dt_sizes: Vec::new(),
            record_buf: Vec::new(),
            encoders: Vec::new(),
            vlsd_payloads: Vec::new(),
            vlsd_marks: Vec::new(),
            vlsd_channel_ids: Vec::new(),
        })
    }

    /// Refuse to start a group's data block a second time: only one can be
    /// linked, so the records of the first would be lost.
    fn check_not_started(&self, cg_id: &str) -> Result<(), MdfError> {
        let problem = if self.open_dts.contains_key(cg_id) {
            "data block already open for channel group"
        } else if self.started_groups.contains_key(cg_id) {
            "a finished data block already has records of channel group"
        } else {
            return Ok(());
        };
        Err(MdfError::InvalidArgument(format!("{problem} '{cg_id}'")))
    }

    /// Write the header of an empty `##DT` block; returns its id and position.
    fn write_dt_header(&mut self) -> Result<(String, u64), MdfError> {
        let header = BlockHeader {
            id: "##DT".to_string(),
            reserved0: 0,
            block_len: HEADER_LEN as u64,
            links_nr: 0,
        };
        let id = self.next_id("dt");
        let position = self.write_block_with_id(&header.to_bytes()?, &id)?;
        Ok((id, position))
    }

    /// Convenience wrapper to start a data block for a channel group without specifying its data group explicitly.
    pub fn start_data_block_for_cg(&mut self, cg_id: &str, record_id_len: u8) -> Result<(), MdfError> {
        let dg = self
            .cg_to_dg
            .get(cg_id)
            .ok_or_else(|| super::init::unknown_group(cg_id))?
            .clone();
        let channels = self
            .cg_channels
            .get(cg_id)
            .ok_or_else(|| MdfError::InvalidArgument("no channels for channel group".into()))?
            .clone();
        self.start_data_block_with(&dg, cg_id, record_id_len, &channels)
    }

    /// Open a DT block for raw byte-level record writing.
    ///
    /// Unlike [`start_data_block_for_cg`](Self::start_data_block_for_cg), this does NOT derive `record_size`
    /// from the channel layout. Instead the caller supplies the source file's
    /// `data_bytes` (= `samples_byte_nr` of the source channel group) and
    /// `invalidation_bytes` (= `invalidation_bytes_nr`). Both fields are
    /// patched onto the new channel group block, and [`write_raw_record`](Self::write_raw_record)
    /// expects byte slices of length `record_id_len + data_bytes + invalidation_bytes`.
    ///
    /// This entry point exists for the cut/merge code paths which copy raw
    /// records (including invalidation bits and any unencoded layout
    /// trailers) verbatim from a source file.
    pub fn start_data_block_for_cg_raw(
        &mut self,
        cg_id: &str,
        record_id_len: u8,
        data_bytes: u32,
        invalidation_bytes: u32,
    ) -> Result<(), MdfError> {
        self.check_not_started(cg_id)?;
        let dg_id = self
            .cg_to_dg
            .get(cg_id)
            .ok_or_else(|| super::init::unknown_group(cg_id))?
            .clone();
        let channels = self
            .cg_channels
            .get(cg_id)
            .ok_or_else(|| MdfError::InvalidArgument("no channels for channel group".into()))?
            .clone();

        // Raw records are written as they come: no encoders. `data_bytes` may
        // stem from a corrupt source file, so do not allocate that much.
        let block = self.open_block(&dg_id, cg_id, record_id_len, data_bytes, invalidation_bytes)?;
        let block = OpenDataBlock { channels, ..block };
        self.open_dts.insert(cg_id.to_string(), block);
        Ok(())
    }

    fn open_dt(&mut self, cg_id: &str) -> Result<&mut OpenDataBlock, MdfError> {
        opened(cg_id, self.open_dts.get_mut(cg_id))
    }

    fn typed_dt(&mut self, cg_id: &str) -> Result<&mut OpenDataBlock, MdfError> {
        typed(cg_id, self.open_dts.get_mut(cg_id))
    }

    /// Run `write` with the open data block of `cg_id` taken out of the map, so
    /// it can write to the file and start new blocks.
    fn with_dt<T>(
        &mut self,
        cg_id: &str,
        write: impl FnOnce(&mut Self, &mut OpenDataBlock) -> Result<T, MdfError>,
    ) -> Result<T, MdfError> {
        self.open_dt(cg_id)?;
        let (key, mut dt) = self.open_dts.remove_entry(cg_id).expect("checked above");
        let result = write(self, &mut dt);
        self.open_dts.insert(key, dt);
        result
    }

    /// Append one record to the currently open DTBLOCK for the given channel group.
    pub fn write_record(&mut self, cg_id: &str, values: &[DecodedValue]) -> Result<(), MdfError> {
        self.write_one(cg_id, values, |_| Ok(()), encode_record)
    }

    /// Fast path for uniform unsigned integer channel groups.
    pub fn write_record_u64(&mut self, cg_id: &str, values: &[u64]) -> Result<(), MdfError> {
        self.write_one(cg_id, values, check_all_unsigned, encode_record_u64)
    }

    fn write_one<T>(
        &mut self,
        cg_id: &str,
        values: &[T],
        check: fn(&OpenDataBlock) -> Result<(), MdfError>,
        encode: fn(&mut OpenDataBlock, &[T]) -> Result<(), MdfError>,
    ) -> Result<(), MdfError> {
        // One lookup: this runs for every record.
        let mut dt = typed(cg_id, self.open_dts.get_mut(cg_id))?;
        dt.check_count(values.len())?;
        check(dt)?;
        // Encode first: a refused record must not start a new block.
        encode(dt, values)?;
        if dt.room_at(self.offset) == 0 {
            self.with_dt(cg_id, Self::split_dt_block)?;
            dt = self.open_dts.get_mut(cg_id).expect("found above");
        }
        self.file.write_all(&dt.record_buf)?;
        self.offset += dt.record_buf.len() as u64;
        dt.record_count += 1;
        Ok(())
    }

    /// Append one record to the open DTBLOCK as a verbatim byte copy.
    ///
    /// Unlike [`write_record`](Self::write_record), this bypasses per-channel encoders and writes
    /// the supplied bytes directly. The slice length must equal the channel
    /// group's `record_size` (record_id + data + invalidation bytes). This is
    /// used by the cut/merge code to preserve raw record content (including
    /// invalidation bits and any unencoded channel layouts) without going
    /// through the decode/re-encode round trip.
    pub fn write_raw_record(&mut self, cg_id: &str, raw: &[u8]) -> Result<(), MdfError> {
        let dt = self.open_dt(cg_id)?;
        if raw.len() != dt.record_size {
            return Err(MdfError::InvalidArgument("raw record size mismatch".into()));
        }
        if raw.is_empty() {
            dt.record_count += 1;
            return Ok(());
        }
        self.write_raw_records(cg_id, raw)
    }

    /// Append whole records, as [`write_raw_record`](Self::write_raw_record)
    /// does one at a time.
    pub(crate) fn write_raw_records(&mut self, cg_id: &str, mut records: &[u8]) -> Result<(), MdfError> {
        while !records.is_empty() {
            let offset = self.offset;
            let dt = self.open_dt(cg_id)?;
            let size = dt.record_size;
            if size == 0 || !records.len().is_multiple_of(size) {
                return Err(MdfError::InvalidArgument("raw record size mismatch".into()));
            }
            let count = dt.room_at(offset).min(records.len() / size);
            if count == 0 {
                self.with_dt(cg_id, Self::split_dt_block)?;
                continue;
            }
            let (now, rest) = records.split_at(count * size);
            self.write_bytes(now)?;
            self.open_dt(cg_id)?.record_count += count as u64;
            records = rest;
        }
        Ok(())
    }

    /// Count `records` records that store nothing: a group of virtual channels.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn add_empty_records(&mut self, cg_id: &str, records: u64) -> Result<(), MdfError> {
        match self.open_dts.get_mut(cg_id) {
            Some(dt) if dt.record_size == 0 => {
                dt.record_count = dt
                    .record_count
                    .checked_add(records)
                    .ok_or_else(|| MdfError::InvalidArgument("too many records in one channel group".into()))?;
                Ok(())
            }
            _ => Err(MdfError::InvalidArgument("raw record size mismatch".into())),
        }
    }

    /// Append multiple records sequentially for the specified channel group.
    /// The provided iterator yields record value slices. All encoded bytes are
    /// buffered and written in a single call to reduce I/O overhead.
    ///
    /// Stops at the first record that is refused; the records before it are
    /// written.
    pub fn write_records<'a, I>(&mut self, cg_id: &str, records: I) -> Result<(), MdfError>
    where
        I: IntoIterator<Item = &'a [DecodedValue]>,
    {
        self.write_batch(cg_id, records, |_| Ok(()), encode_record)
    }

    /// Batch write for uniform unsigned integer channel groups.
    pub fn write_records_u64<'a, I>(&mut self, cg_id: &str, records: I) -> Result<(), MdfError>
    where
        I: IntoIterator<Item = &'a [u64]>,
    {
        self.write_batch(cg_id, records, check_all_unsigned, encode_record_u64)
    }

    /// Batch write for uniform f64/f32 channel groups.
    ///
    /// Each item yielded by `records` is a slice of `f64` values — one per
    /// channel — for a single record. This avoids the `DecodedValue`
    /// allocation overhead of `write_records` while still supporting mixed
    /// 32-/64-bit float groups: channels whose encoder is `F32` will have
    /// their value narrowed to `f32` automatically.
    ///
    /// Returns an error if any encoder is not a float type.
    pub fn write_records_f64<'a, I>(&mut self, cg_id: &str, records: I) -> Result<(), MdfError>
    where
        I: IntoIterator<Item = &'a [f64]>,
    {
        let is_float = |e: &ChannelEncoder| matches!(e, ChannelEncoder::F32 { .. } | ChannelEncoder::F64 { .. });
        self.write_batch(
            cg_id,
            records,
            move |dt| dt.check_encoders(is_float, "float"),
            encode_record_f64,
        )
    }

    fn write_batch<'a, T: 'a>(
        &mut self,
        cg_id: &str,
        records: impl IntoIterator<Item = &'a [T]>,
        check: impl Fn(&OpenDataBlock) -> Result<(), MdfError>,
        encode: fn(&mut OpenDataBlock, &[T]) -> Result<(), MdfError>,
    ) -> Result<(), MdfError> {
        self.typed_dt(cg_id)?;
        self.with_dt(cg_id, |writer, dt| {
            check(dt)?;
            let mut buffer = Vec::new();
            // Records count once they are written.
            let mut buffered = 0;
            let mut room = dt.room_at(writer.offset);
            let result = records.into_iter().try_for_each(|record| {
                dt.check_count(record.len())?;
                encode(dt, record)?;
                if room == 0 {
                    let (written, count) = (writer.write_bytes(&buffer), std::mem::take(&mut buffered));
                    buffer.clear();
                    written?;
                    dt.record_count += count;
                    writer.split_dt_block(dt)?;
                    room = dt.room();
                }
                buffer.extend_from_slice(&dt.record_buf);
                buffered += 1;
                room -= 1;
                Ok(())
            });
            // The records before a refused one are kept.
            writer.write_bytes(&buffer)?;
            dt.record_count += buffered;
            result
        })
    }

    /// Close the current `##DT` block of a group and start the next one. An
    /// empty block is replaced instead, and its header stays unused in the file.
    fn split_dt_block(&mut self, dt: &mut OpenDataBlock) -> Result<(), MdfError> {
        if dt.record_count == 0 {
            let (id, position) = self.write_dt_header()?;
            dt.start_pos = position;
            dt.dt_positions.pop();
            dt.dt_positions.push(position);
            if dt.dt_positions.len() == 1 {
                self.update_block_link(&dt.dg_id, 40, &id)?;
            }
            return Ok(());
        }
        let size = dt.block_len();
        self.update_link(dt.start_pos + 8, size)?;
        // If the next block cannot be started, this one stays the current one.
        let (_, position) = self.write_dt_header()?;
        dt.total_record_count += dt.record_count;
        dt.dt_sizes.push(size);
        dt.start_pos = position;
        dt.record_count = 0;
        dt.dt_positions.push(position);
        Ok(())
    }

    /// Columnar write for uniform f64 channel groups: `write_columns` with one
    /// `&[f64]` slice per channel.
    pub fn write_columns_f64(&mut self, cg_id: &str, columns: &[&[f64]]) -> Result<(), MdfError> {
        let columns: Vec<ColumnData<'_>> = columns.iter().map(|column| ColumnData::F64(column)).collect();
        self.write_columns(cg_id, &columns)
    }

    /// Columnar write for mixed-type channel groups.
    ///
    /// `columns` holds one [`ColumnData`] per channel. All columns must have
    /// the same length. Each `ColumnData` variant must match the corresponding
    /// channel's encoder type. Values are written column-by-column into a
    /// record buffer and flushed in large chunks, avoiding per-record dispatch
    /// overhead.
    pub fn write_columns(&mut self, cg_id: &str, columns: &[ColumnData<'_>]) -> Result<(), MdfError> {
        self.typed_dt(cg_id)?;
        self.with_dt(cg_id, |writer, dt| {
            let rows = check_columns(dt, columns)?;
            let mut buffer = Vec::new();
            let mut row = 0;
            while row < rows {
                let count = dt.room_at(writer.offset).min(rows - row);
                if count == 0 {
                    writer.split_dt_block(dt)?;
                    continue;
                }
                // Bytes between the channels stay zero: every chunk sets the
                // same ones.
                buffer.resize(count * dt.record_size, 0);
                for (column, encoder) in columns.iter().zip(&dt.encoders) {
                    let size = dt.record_size;
                    let rows = row..row + count;
                    match (column, encoder) {
                        (ColumnData::F64(values), ChannelEncoder::F64 { offset }) => {
                            store_column::<_, 8, 8>(&mut buffer, size, *offset, &values[rows], f64::to_le_bytes);
                        }
                        (ColumnData::F32(values), ChannelEncoder::F32 { offset }) => {
                            store_column::<_, 4, 4>(&mut buffer, size, *offset, &values[rows], f32::to_le_bytes);
                        }
                        (ColumnData::U64(values), ChannelEncoder::UInt { offset, bytes, .. }) => {
                            store_integers(&mut buffer, size, (*offset, *bytes), &values[rows], u64::to_le_bytes);
                        }
                        (ColumnData::I64(values), ChannelEncoder::Int { offset, bytes, .. }) => {
                            store_integers(&mut buffer, size, (*offset, *bytes), &values[rows], i64::to_le_bytes);
                        }
                        _ => unreachable!("refused by check_columns"),
                    }
                }
                writer.write_bytes(&buffer)?;
                dt.record_count += count as u64;
                row += count;
            }
            Ok(())
        })
    }

    /// Finalize the currently open DTBLOCK for a given channel group and patch its size field.
    pub fn finish_data_block(&mut self, cg_id: &str) -> Result<(), MdfError> {
        let mut dt = self.open_dts.remove(cg_id).ok_or_else(|| not_open(cg_id))?;
        let size = dt.block_len();
        self.update_link(dt.start_pos + 8, size)?;
        dt.dt_sizes.push(size);
        dt.total_record_count += dt.record_count;
        self.update_block_u64(cg_id, 80, dt.total_record_count)?;
        if dt.total_record_count == 0 {
            // Nothing is lost by starting this group again.
            self.started_groups.remove(cg_id);
        }

        if dt.dt_positions.len() > 1 {
            let dl_id = self.next_id("dl");
            // Lengths in a list are those of the DATA SECTIONS: the block
            // length minus the 24-byte header. Only the last block may differ
            // in an equal-length list; blocks cut short because another group
            // wrote records need the offset of each one.
            let lengths: Vec<u64> = dt.dt_sizes.iter().map(|size| size - HEADER_LEN as u64).collect();
            let (last, others) = lengths.split_last().expect("several blocks");
            let equal = others.iter().all(|len| len == &lengths[0]) && *last <= lengths[0];
            let dl_block = if equal {
                DataListBlock::new_equal(dt.dt_positions.clone(), lengths[0])
            } else {
                let mut offsets = vec![0];
                others
                    .iter()
                    .for_each(|len| offsets.push(offsets[offsets.len() - 1] + len));
                DataListBlock::new_variable(dt.dt_positions.clone(), offsets)
            };
            let dl_bytes = dl_block.to_bytes()?;
            let _pos = self.write_block_with_id(&dl_bytes, &dl_id)?;
            let dg_data_link_offset = 40;
            self.update_block_link(&dt.dg_id, dg_data_link_offset, &dl_id)?;
        }

        for i in 0..dt.vlsd_payloads.len() {
            let payload = match dt.vlsd_payloads[i].take() {
                Some(p) => p,
                None => continue,
            };
            let cn_id = match dt.vlsd_channel_ids[i].clone() {
                Some(id) => id,
                None => continue,
            };
            let sd_id = self.next_id("sd");
            self.write_signal_block(&payload, &sd_id)?;
            let cn_data_offset = 64u64;
            self.update_block_link(&cn_id, cn_data_offset, &sd_id)?;
        }
        Ok(())
    }
}

fn opened<'a>(cg_id: &str, dt: Option<&'a mut OpenDataBlock>) -> Result<&'a mut OpenDataBlock, MdfError> {
    dt.ok_or_else(|| not_open(cg_id))
}

fn not_open(cg_id: &str) -> MdfError {
    MdfError::InvalidArgument(format!("no open data block for group '{cg_id}'"))
}

/// The open data block for writing channel values: refused for one opened with
/// `start_data_block_for_cg_raw`.
fn typed<'a>(cg_id: &str, dt: Option<&'a mut OpenDataBlock>) -> Result<&'a mut OpenDataBlock, MdfError> {
    let dt = opened(cg_id, dt)?;
    if dt.record_buf.len() != dt.record_size {
        return Err(MdfError::InvalidArgument(
            "the data block was opened for raw records: use write_raw_record".into(),
        ));
    }
    Ok(dt)
}

fn check_all_unsigned(dt: &OpenDataBlock) -> Result<(), MdfError> {
    dt.check_encoders(|e| matches!(e, ChannelEncoder::UInt { .. }), "unsigned")
}

/// Check that `columns` can be written to the group and return their length.
/// Values that do not fit are refused here, before anything is written.
fn check_columns(dt: &OpenDataBlock, columns: &[ColumnData<'_>]) -> Result<usize, MdfError> {
    if columns.len() != dt.encoders.len() {
        return Err(MdfError::InvalidArgument(format!(
            "expected {} columns for this group, got {}",
            dt.encoders.len(),
            columns.len()
        )));
    }
    let rows = columns.first().map_or(0, ColumnData::len);
    for (index, (column, encoder)) in columns.iter().zip(&dt.encoders).enumerate() {
        if column.len() != rows {
            return Err(MdfError::InvalidArgument(format!(
                "column length mismatch: column 0 has {rows} values, another has {}",
                column.len()
            )));
        }
        match (column, encoder) {
            (ColumnData::F64(_), ChannelEncoder::F64 { .. }) | (ColumnData::F32(_), ChannelEncoder::F32 { .. }) => {}
            (ColumnData::U64(values), ChannelEncoder::UInt { bits, .. }) => {
                if *bits < 64 {
                    values.iter().try_for_each(|v| check_unsigned_fits(*v, *bits))?;
                }
            }
            (ColumnData::I64(values), ChannelEncoder::Int { bits, .. }) => {
                if *bits < 64 {
                    values.iter().try_for_each(|v| check_signed_fits(*v, *bits))?;
                }
            }
            _ => {
                return Err(MdfError::InvalidArgument(format!(
                    "column {index} holds {} values but its channel is a {} channel",
                    column.kind(),
                    encoder.kind()
                )));
            }
        }
    }
    Ok(rows)
}
