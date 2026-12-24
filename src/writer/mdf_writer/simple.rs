//! The name-based writer API of the cross-language contract.
//!
//! These methods are what the Python and TypeScript `MdfWriter` classes
//! expose one-to-one (see `docs/API.md`). They sit on top of the
//! closure-based `*_with` building blocks, which remain available for code
//! that needs full control over the written blocks.

use super::MdfWriter;
use crate::blocks::attachment_block::AttachmentBlock;
use crate::blocks::common::DataType;
use crate::blocks::text_block::TextBlock;
use crate::error::MdfError;
use crate::parsing::decoder::DecodedValue;

/// Writer block-id prefix of `##AT` blocks (`at_0`, `at_1`, …).
const ATTACHMENT_ID_PREFIX: &str = "at_";

/// A record value as a dynamically typed binding (Python, JavaScript) hands
/// it over, before it is matched against its channel's data type.
#[cfg_attr(not(any(feature = "pyo3", feature = "wasm")), allow(dead_code))]
pub(crate) enum PlainValue<'a> {
    /// An integer (`int`, `bigint`).
    Int(i128),
    /// A floating-point number (`float`, `number`).
    Float(f64),
    Text(&'a str),
    Bytes(&'a [u8]),
    /// A boolean — never a valid record value.
    Bool,
    /// Anything else — never a valid record value.
    Other,
}

/// Turn a binding's plain value into the [`DecodedValue`] a channel of
/// `data_type` encodes. The one place the coercion rules live, so Python and
/// TypeScript accept and refuse exactly the same values:
///
/// * float channels take any number;
/// * integer channels take integers, and numbers with an integral value, that
///   are in range — never fractions, `NaN` or (for unsigned) negatives;
/// * text channels take text, `ByteArray` channels take bytes;
/// * booleans are refused.
#[cfg_attr(not(any(feature = "pyo3", feature = "wasm")), allow(dead_code))]
pub(crate) fn record_value(
    value: PlainValue<'_>,
    data_type: &DataType,
    index: usize,
) -> Result<DecodedValue, MdfError> {
    let refuse = |expected: &str| {
        MdfError::InvalidArgument(format!(
            "record value at index {index} must be {expected} for a {} channel",
            data_type.name()
        ))
    };
    match data_type {
        DataType::FloatLE => match value {
            PlainValue::Float(f) => Ok(DecodedValue::Float(f)),
            PlainValue::Int(i) => Ok(DecodedValue::Float(i as f64)),
            _ => Err(refuse("a number")),
        },
        DataType::UnsignedIntegerLE => {
            let expected = "a non-negative integer";
            match value {
                PlainValue::Int(i) => u64::try_from(i)
                    .map(DecodedValue::UnsignedInteger)
                    .map_err(|_| refuse(expected)),
                PlainValue::Float(f) if f.fract() == 0.0 && (0.0..18446744073709551616.0).contains(&f) => {
                    Ok(DecodedValue::UnsignedInteger(f as u64))
                }
                _ => Err(refuse(expected)),
            }
        }
        DataType::SignedIntegerLE => {
            let expected = "an integer";
            match value {
                PlainValue::Int(i) => i64::try_from(i)
                    .map(DecodedValue::SignedInteger)
                    .map_err(|_| refuse(expected)),
                PlainValue::Float(f)
                    if f.fract() == 0.0 && (-9223372036854775808.0..9223372036854775808.0).contains(&f) =>
                {
                    Ok(DecodedValue::SignedInteger(f as i64))
                }
                _ => Err(refuse(expected)),
            }
        }
        dt if dt.is_string() => match value {
            PlainValue::Text(s) => Ok(DecodedValue::String(s.to_string())),
            _ => Err(refuse("a string")),
        },
        DataType::ByteArray => match value {
            PlainValue::Bytes(b) => Ok(DecodedValue::ByteArray(b.to_vec())),
            _ => Err(refuse("bytes")),
        },
        _ => Err(refuse("left out: the writer cannot encode values")),
    }
}

impl MdfWriter {
    /// Set the measurement start time (nanoseconds since the Unix epoch, UTC).
    ///
    /// `init_mdf_file` stamps the header with the current time; call this
    /// afterwards to anchor the file to a specific timestamp. See
    /// [`set_start_time_with`](Self::set_start_time_with) for time-zone fields.
    pub fn set_start_time(&mut self, abs_time_ns: u64) -> Result<(), MdfError> {
        self.set_start_time_with(abs_time_ns, 0, 0, 0, 0)
    }

    /// Add a channel group (in its own data group) and return its id.
    pub fn add_channel_group(&mut self, name: Option<&str>) -> Result<String, MdfError> {
        let cg_id = self.add_channel_group_with(None, |_cg| {})?;
        if let Some(name) = name {
            self.set_channel_group_name(&cg_id, name)?;
        }
        Ok(cg_id)
    }

    /// Add a channel of `data_type` and return its id.
    ///
    /// Numeric types get their default width — **32 bits** for integers and
    /// floats (use `add_float_channel` / `add_int_channel` / `add_sint_channel`
    /// for 64-bit channels); a value that does not fit is refused by
    /// `write_record`. Text types and `ByteArray` are written as
    /// variable-length channels, text in the type's own encoding. Big-endian
    /// and other types the writer cannot encode are refused.
    ///
    /// Channels are laid out in the order they are added; `write_record`
    /// expects one value per channel in that order.
    pub fn add_channel(&mut self, group_id: &str, name: &str, data_type: DataType) -> Result<String, MdfError> {
        if data_type.is_string() || data_type == DataType::ByteArray {
            return self.add_vlsd_channel(group_id, name, data_type);
        }
        if !matches!(
            data_type,
            DataType::FloatLE | DataType::UnsignedIntegerLE | DataType::SignedIntegerLE
        ) {
            return Err(MdfError::InvalidArgument(format!(
                "cannot write {} channels: the writer supports FloatLE, UnsignedIntegerLE, \
                 SignedIntegerLE, the text types and ByteArray",
                data_type.name()
            )));
        }
        let bits = data_type.default_bits();
        self.add_fixed_channel(group_id, name, data_type, bits)
    }

    /// Add a 64-bit float channel and mark it as the group's master (time)
    /// channel. Add it first, before the group's data channels.
    pub fn add_time_channel(&mut self, group_id: &str, name: &str) -> Result<String, MdfError> {
        let id = self.add_fixed_channel(group_id, name, DataType::FloatLE, 64)?;
        self.set_time_channel(&id)?;
        Ok(id)
    }

    /// Add a 64-bit little-endian float (`f64`) channel.
    pub fn add_float_channel(&mut self, group_id: &str, name: &str) -> Result<String, MdfError> {
        self.add_fixed_channel(group_id, name, DataType::FloatLE, 64)
    }

    /// Add a 32-bit little-endian float (`f32`) channel.
    pub fn add_float32_channel(&mut self, group_id: &str, name: &str) -> Result<String, MdfError> {
        self.add_fixed_channel(group_id, name, DataType::FloatLE, 32)
    }

    /// Add a 64-bit little-endian **unsigned** integer (`u64`) channel.
    pub fn add_int_channel(&mut self, group_id: &str, name: &str) -> Result<String, MdfError> {
        self.add_fixed_channel(group_id, name, DataType::UnsignedIntegerLE, 64)
    }

    /// Add a 64-bit little-endian **signed** integer (`i64`) channel.
    pub fn add_sint_channel(&mut self, group_id: &str, name: &str) -> Result<String, MdfError> {
        self.add_fixed_channel(group_id, name, DataType::SignedIntegerLE, 64)
    }

    /// Add a variable-length UTF-8 string channel.
    pub fn add_string_channel(&mut self, group_id: &str, name: &str) -> Result<String, MdfError> {
        self.add_vlsd_channel(group_id, name, DataType::StringUtf8)
    }

    /// Attach a linear conversion (`physical = offset + factor * raw`) to a
    /// channel. Call before `start_data_block`.
    pub fn add_linear_conversion(&mut self, channel_id: &str, offset: f64, factor: f64) -> Result<(), MdfError> {
        self.write_linear_conversion(offset, factor, Some(channel_id))?;
        Ok(())
    }

    /// Attach a value-to-text conversion to a channel: each `(value, text)`
    /// pair maps a raw integer to a label, anything else to `default_text`.
    /// Call before `start_data_block`.
    pub fn add_value_to_text_conversion(
        &mut self,
        channel_id: &str,
        mapping: &[(i64, &str)],
        default_text: &str,
    ) -> Result<(), MdfError> {
        self.write_value_to_text_conversion(mapping, default_text, Some(channel_id))?;
        Ok(())
    }

    /// Open the data block of a channel group. Call after all of the group's
    /// channels (and conversions) are added, before writing records.
    pub fn start_data_block(&mut self, group_id: &str) -> Result<(), MdfError> {
        self.start_data_block_for_cg(group_id, 0)
    }

    /// Embed a file as an attachment (`##AT` block) and return its index in
    /// the reader's `attachments()` list.
    ///
    /// `data` is stored inside the MDF file — zlib-compressed when `compress`
    /// — with its MD5 checksum; `mime_type` (e.g. `"text/plain"`) and
    /// `comment` are optional. Call after `init_mdf_file` and while no data
    /// block is open.
    pub fn add_attachment(
        &mut self,
        file_name: &str,
        data: &[u8],
        mime_type: Option<&str>,
        comment: Option<&str>,
        compress: bool,
    ) -> Result<usize, MdfError> {
        self.check_attachment_allowed()?;
        let (mut block, payload) = crate::attachment::encode(data, compress);
        block.file_name_addr = self.write_block(&TextBlock::new(file_name).to_bytes()?)?;
        if let Some(mime_type) = mime_type {
            block.mime_type_addr = self.write_block(&TextBlock::new(mime_type).to_bytes()?)?;
        }
        if let Some(comment) = comment {
            block.comment_addr = self.write_block(&TextBlock::new(comment).to_bytes()?)?;
        }
        Ok(self.write_attachment_block(&block, &payload)?.0)
    }

    /// Refuse attachments before `init_mdf_file` or while a data block is
    /// open (its records are streamed to the file, so no other block may be
    /// written in between).
    pub(crate) fn check_attachment_allowed(&self) -> Result<(), MdfError> {
        if self.get_block_position("hd_block").is_none() {
            return Err(MdfError::InvalidArgument(
                "add_attachment: call init_mdf_file first".to_string(),
            ));
        }
        if !self.open_dts.is_empty() {
            return Err(MdfError::InvalidArgument(
                "add_attachment: a data block is open; call finish_data_block first".to_string(),
            ));
        }
        Ok(())
    }

    /// Write an `##AT` block (its `next` link is ignored) with `payload` and
    /// append it to the file's attachment chain. Returns its index and file
    /// offset.
    pub(crate) fn write_attachment_block(
        &mut self,
        block: &AttachmentBlock,
        payload: &[u8],
    ) -> Result<(usize, u64), MdfError> {
        self.check_attachment_allowed()?;
        let index = self
            .block_positions
            .keys()
            .filter(|k| k.starts_with(ATTACHMENT_ID_PREFIX))
            .count();
        let at_id = format!("{ATTACHMENT_ID_PREFIX}{index}");
        let block = AttachmentBlock {
            next_at_addr: 0,
            ..block.clone()
        };
        let position = self.write_block_with_id(&block.to_bytes(payload)?, &at_id)?;
        match index {
            // ##HD link 3 (hd_at_first) is at offset 24 + 3 * 8.
            0 => self.update_block_link("hd_block", 48, &at_id)?,
            // ##AT link 0 (at_at_next).
            _ => self.update_block_link(&format!("{ATTACHMENT_ID_PREFIX}{}", index - 1), 24, &at_id)?,
        }
        Ok((index, position))
    }

    /// Data types of a group's channels, in record order.
    pub fn channel_data_types(&self, group_id: &str) -> Result<Vec<DataType>, MdfError> {
        self.cg_channels
            .get(group_id)
            .map(|chs| chs.iter().map(|ch| ch.data_type.clone()).collect())
            .ok_or_else(|| MdfError::InvalidArgument(format!("unknown channel group '{group_id}'")))
    }

    /// Append one record of plain values, which `value(position, data type)`
    /// turns into what the channel at that position encodes (see
    /// [`record_value`]). What the bindings' `write_record` calls.
    #[cfg_attr(not(any(feature = "pyo3", feature = "wasm")), allow(dead_code))]
    pub(crate) fn write_plain_record<E: From<MdfError>>(
        &mut self,
        group_id: &str,
        count: usize,
        mut value: impl FnMut(usize, &DataType) -> Result<DecodedValue, E>,
    ) -> Result<(), E> {
        let channels = &self
            .open_dts
            .get(group_id)
            .ok_or_else(|| MdfError::InvalidArgument(format!("no open data block for group '{group_id}'")))?
            .channels;
        if count != channels.len() {
            return Err(MdfError::InvalidArgument(format!(
                "expected {} values for this group, got {count}",
                channels.len()
            ))
            .into());
        }
        let record = channels
            .iter()
            .enumerate()
            .map(|(i, channel)| value(i, &channel.data_type))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(self.write_record(group_id, &record)?)
    }

    /// Id of the channel most recently added to a group (the link target for
    /// the next one).
    fn last_channel(&self, group_id: &str) -> Result<Option<String>, MdfError> {
        self.cg_channel_ids
            .get(group_id)
            .map(|ids| ids.last().cloned())
            .ok_or_else(|| MdfError::InvalidArgument(format!("unknown channel group '{group_id}'")))
    }

    fn add_fixed_channel(
        &mut self,
        group_id: &str,
        name: &str,
        data_type: DataType,
        bit_count: u32,
    ) -> Result<String, MdfError> {
        let prev = self.last_channel(group_id)?;
        self.add_channel_with(group_id, prev.as_deref(), |ch| {
            ch.data_type = data_type;
            ch.name = Some(name.to_string());
            ch.bit_count = bit_count;
        })
    }

    fn add_vlsd_channel(&mut self, group_id: &str, name: &str, data_type: DataType) -> Result<String, MdfError> {
        let prev = self.last_channel(group_id)?;
        self.add_channel_with(group_id, prev.as_deref(), |ch| {
            ch.data_type = data_type;
            ch.name = Some(name.to_string());
            ch.channel_type = 1; // VLSD
            ch.data = 1; // routed to the SD-block writer; patched on finish
            ch.bit_count = 64; // record slot holds a u64 offset
        })
    }
}
