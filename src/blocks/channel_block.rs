use byteorder::{ByteOrder, LittleEndian};

use crate::blocks::common::BlockParse;
use crate::blocks::common::{BlockHeader, DataType, bytes_from, slice_at};
use crate::blocks::text_block::TextBlock;
use crate::error::MdfError;
use std::borrow::Cow;

use crate::blocks::conversion::ConversionBlock;

/// Length of a `##CN` data section (format and range fields).
const CN_DATA_LEN: usize = 72;

/// Offset of a `##CN` block's link to its signal data (`cn_data`).
pub(crate) const CN_DATA_LINK: u64 = 64;

/// `cn_flags` bits 0 and 1: all values are invalid, and the channel has an
/// invalidation bit.
pub(crate) const CN_FLAGS_INVALIDATION: u32 = 0b11;

/// `cn_flags` bit 3: `min_raw_value` and `max_raw_value` hold the value range.
pub(crate) const CN_FLAG_RANGE_VALID: u32 = 1 << 3;

/// `cn_flags` bit 12: three `cn_default_x` links follow the attachment links.
pub const CN_FLAG_DEFAULT_X: u32 = 1 << 12;

#[derive(Debug, Clone)]
pub struct ChannelBlock {
    pub header: BlockHeader, // Common header
    // The rest of your fields:
    pub next_ch_addr: u64,         // 8 bytes
    pub component_addr: u64,       // 8 bytes
    pub name_addr: u64,            // 8 bytes – pointer to a TextBlock containing the channel name
    pub source_addr: u64,          // 8 bytes
    pub conversion_addr: u64,      // 8 bytes
    pub data: u64,                 // 8 bytes
    pub unit_addr: u64,            // 8 bytes
    pub comment_addr: u64,         // 8 bytes
    pub channel_type: u8,          // 1 byte
    pub sync_type: u8,             // 1 byte
    pub data_type: DataType,       // Data type enum
    pub bit_offset: u8,            // 1 byte
    pub byte_offset: u32,          // 4 bytes
    pub bit_count: u32,            // 4 bytes
    pub flags: u32,                // 4 bytes
    pub pos_invalidation_bit: u32, // 4 bytes
    pub precision: u8,             // 1 byte
    pub reserved1: u8,             // 1 byte
    pub attachment_nr: u16,        // 2 bytes
    pub min_raw_value: f64,        // 8 bytes
    pub max_raw_value: f64,        // 8 bytes
    pub lower_limit: f64,          // 8 bytes
    pub upper_limit: f64,          // 8 bytes
    pub lower_ext_limit: f64,      // 8 bytes
    pub upper_ext_limit: f64,      // 8 bytes
    /// `cn_at_reference`: links to the `##AT` blocks this channel refers to
    /// (e.g. a bus database). Written as extra links after the fixed eight;
    /// `to_bytes` writes `attachment_nr` as their count.
    pub attachment_addrs: Vec<u64>,

    pub name: Option<String>,
    /// The parsed conversion. `None` when the channel has none, or when the
    /// file's channels share too much conversion data to load it for each.
    pub conversion: Option<ConversionBlock>,
}

impl BlockParse<'_> for ChannelBlock {
    const ID: &'static str = "##CN";
    /// Creates a ChannelBlock from a 160-byte slice.
    /// This version does NOT automatically resolve the channel name.
    fn from_bytes(bytes: &[u8]) -> Result<Self, MdfError> {
        let header = Self::parse_header(bytes)?;

        // Eight fixed links, then `cn_attachment_count` attachment links and,
        // with flag bit 12, three default-X links: the data section starts
        // after all of them.
        if header.links_nr < 8 {
            return Err(MdfError::InvalidFile(format!(
                "##CN block declares {} links; at least 8 are required",
                header.links_nr
            )));
        }
        let links = usize::try_from(header.links_nr).unwrap_or(usize::MAX);
        let d = links.saturating_mul(8).saturating_add(24);
        let expected_bytes = d.saturating_add(CN_DATA_LEN);
        if bytes.len() < expected_bytes {
            return Err(MdfError::TooShortBuffer {
                actual: bytes.len(),
                expected: expected_bytes,
                file: file!(),
                line: line!(),
            });
        }
        let link = |i: usize| LittleEndian::read_u64(&bytes[24 + i * 8..32 + i * 8]);
        let attachment_nr = LittleEndian::read_u16(&bytes[d + 22..d + 24]);
        let attachment_addrs = (8..links.min(8 + attachment_nr as usize)).map(link).collect();

        Ok(Self {
            header,
            next_ch_addr: link(0),
            component_addr: link(1),
            name_addr: link(2),
            source_addr: link(3),
            conversion_addr: link(4),
            data: link(5),
            unit_addr: link(6),
            comment_addr: link(7),
            channel_type: bytes[d],
            sync_type: bytes[d + 1],
            data_type: DataType::from_u8(bytes[d + 2]),
            bit_offset: bytes[d + 3],
            byte_offset: LittleEndian::read_u32(&bytes[d + 4..d + 8]),
            bit_count: LittleEndian::read_u32(&bytes[d + 8..d + 12]),
            flags: LittleEndian::read_u32(&bytes[d + 12..d + 16]),
            pos_invalidation_bit: LittleEndian::read_u32(&bytes[d + 16..d + 20]),
            precision: bytes[d + 20],
            reserved1: bytes[d + 21],
            attachment_nr,
            min_raw_value: LittleEndian::read_f64(&bytes[d + 24..d + 32]),
            max_raw_value: LittleEndian::read_f64(&bytes[d + 32..d + 40]),
            lower_limit: LittleEndian::read_f64(&bytes[d + 40..d + 48]),
            upper_limit: LittleEndian::read_f64(&bytes[d + 48..d + 56]),
            lower_ext_limit: LittleEndian::read_f64(&bytes[d + 56..d + 64]),
            upper_ext_limit: LittleEndian::read_f64(&bytes[d + 64..d + 72]),
            attachment_addrs,
            name: None,
            conversion: None,
        })
    }
}

impl ChannelBlock {
    /// Serializes the ChannelBlock to bytes according to MDF 4.1 specification.
    ///
    /// # Structure (160 bytes total):
    /// - BlockHeader (24 bytes): Standard block header with id="##CN"
    /// - Link section (64 bytes): Eight 8-byte links to other blocks
    ///   * next_ch_addr: Link to next channel block
    ///   * component_addr: Link to component block
    ///   * name_addr: Link to name text block
    ///   * source_addr: Link to source block
    ///   * conversion_addr: Link to conversion block
    ///   * data: Signal data (or link to data block depending on type)
    ///   * unit_addr: Link to unit text block
    ///   * comment_addr: Link to comment text block
    /// - Format section (24 bytes): Information about data format
    ///   * channel_type: Channel type (1 byte)
    ///   * sync_type: Sync type (1 byte)
    ///   * data_type: Data type (1 byte)
    ///   * bit_offset: Bit offset (1 byte)
    ///   * byte_offset: Byte offset (4 bytes)
    ///   * bit_count: Bit count (4 bytes)
    ///   * flags: Flags (4 bytes)
    ///   * pos_invalidation_bit: Invalidation bit position (4 bytes)
    ///   * precision: Precision (1 byte)
    ///   * reserved1: Reserved space (1 byte)
    ///   * attachment_nr: Attachment number (2 bytes)
    /// - Range section (48 bytes): Six 8-byte double values for range information
    ///   * min_raw_value: Minimum raw value (f64)
    ///   * max_raw_value: Maximum raw value (f64)
    ///   * lower_limit: Lower limit (f64)
    ///   * upper_limit: Upper limit (f64)
    ///   * lower_ext_limit: Lower extended limit (f64)
    ///   * upper_ext_limit: Upper extended limit (f64)
    ///
    /// # Notes
    /// - The `name` and `conversion` fields are not serialized directly
    ///   as they are resolved separately via the corresponding link addresses.
    ///
    /// # Returns
    /// - `Ok(Vec<u8>)` containing the serialized channel block
    /// - `Err(MdfError)` if serialization fails
    pub fn to_bytes(&self) -> Result<Vec<u8>, MdfError> {
        // Validate the header before serializing
        if self.header.id != "##CN" {
            return Err(MdfError::BlockSerializationError(format!(
                "ChannelBlock must have ID '##CN', found '{}'",
                self.header.id
            )));
        }

        let attachment_nr = u16::try_from(self.attachment_addrs.len()).map_err(|_| {
            MdfError::BlockSerializationError("a channel can reference at most 65535 attachments".to_string())
        })?;
        let links_nr = 8 + self.attachment_addrs.len() as u64;
        let block_len = 24 + links_nr * 8 + CN_DATA_LEN as u64;
        let header = BlockHeader {
            block_len,
            links_nr,
            ..self.header.clone()
        };

        // Create a buffer with exact capacity for efficiency
        let mut buffer = Vec::with_capacity(block_len as usize);

        // 1. Write the block header (24 bytes)
        buffer.extend_from_slice(&header.to_bytes()?);

        // 2. Write the link addresses (64 bytes total, 8 links at 8 bytes each)
        buffer.extend_from_slice(&self.next_ch_addr.to_le_bytes()); // Next channel block
        buffer.extend_from_slice(&self.component_addr.to_le_bytes()); // Component block
        buffer.extend_from_slice(&self.name_addr.to_le_bytes()); // Name text block
        buffer.extend_from_slice(&self.source_addr.to_le_bytes()); // Source block
        buffer.extend_from_slice(&self.conversion_addr.to_le_bytes()); // Conversion block
        buffer.extend_from_slice(&self.data.to_le_bytes()); // Signal data
        buffer.extend_from_slice(&self.unit_addr.to_le_bytes()); // Unit text block
        buffer.extend_from_slice(&self.comment_addr.to_le_bytes()); // Comment text block
        for addr in &self.attachment_addrs {
            buffer.extend_from_slice(&addr.to_le_bytes()); // cn_at_reference
        }

        // 3. Write the format section (24 bytes)
        buffer.push(self.channel_type); // Channel type (1 byte)
        buffer.push(self.sync_type); // Sync type (1 byte)
        // Convert DataType enum to u8 using the enum's to_u8() method
        buffer.push(self.data_type.to_u8()); // Data type (1 byte)
        buffer.push(self.bit_offset); // Bit offset (1 byte)
        buffer.extend_from_slice(&self.byte_offset.to_le_bytes()); // Byte offset (4 bytes)
        buffer.extend_from_slice(&self.bit_count.to_le_bytes()); // Bit count (4 bytes)
        // The cn_default_x links are not written, so neither is their flag.
        buffer.extend_from_slice(&(self.flags & !CN_FLAG_DEFAULT_X).to_le_bytes()); // Flags (4 bytes)
        buffer.extend_from_slice(&self.pos_invalidation_bit.to_le_bytes()); // Invalidation bit pos (4 bytes)
        buffer.push(self.precision); // Precision (1 byte)
        buffer.push(self.reserved1); // Reserved (1 byte)
        buffer.extend_from_slice(&attachment_nr.to_le_bytes()); // Attachment count (2 bytes)

        // 4. Write the range section (48 bytes, 6 doubles at 8 bytes each)
        buffer.extend_from_slice(&self.min_raw_value.to_le_bytes()); // Minimum raw value (f64)
        buffer.extend_from_slice(&self.max_raw_value.to_le_bytes()); // Maximum raw value (f64)
        buffer.extend_from_slice(&self.lower_limit.to_le_bytes()); // Lower limit (f64)
        buffer.extend_from_slice(&self.upper_limit.to_le_bytes()); // Upper limit (f64)
        buffer.extend_from_slice(&self.lower_ext_limit.to_le_bytes()); // Lower extended limit (f64)
        buffer.extend_from_slice(&self.upper_ext_limit.to_le_bytes()); // Upper extended limit (f64)

        debug_assert_eq!(buffer.len() as u64, block_len);

        Ok(buffer)
    }

    /// Load the channel name from the file using the stored `name_addr`.
    ///
    /// # Arguments
    /// * `file_data` - Memory mapped bytes of the entire MDF file.
    ///
    /// # Returns
    /// `Ok(())` on success or an [`MdfError`] if the referenced block is
    /// incomplete.
    pub fn resolve_name(&mut self, file_data: &[u8]) -> Result<(), MdfError> {
        if self.name.is_none() && self.name_addr != 0 {
            // A name outside the file leaves the channel unnamed.
            if let Ok(block) = bytes_from(file_data, self.name_addr, 24) {
                let text_block = TextBlock::from_bytes(block)?;
                self.name = Some(text_block.text);
            }
        }
        Ok(())
    }

    /// Resolve and store the conversion block pointed to by `conversion_addr`.
    ///
    /// # Arguments
    /// * `bytes` - Memory mapped MDF file bytes.
    ///
    /// # Returns
    /// `Ok(())` on success or an [`MdfError`] if the conversion block cannot be
    /// read or parsed.
    pub fn resolve_conversion(&mut self, bytes: &[u8]) -> Result<(), MdfError> {
        if self.conversion.is_none() && self.conversion_addr != 0 {
            self.conversion = Some(self.parse_conversion(bytes)?);
        }
        Ok(())
    }

    fn parse_conversion(&self, bytes: &[u8]) -> Result<ConversionBlock, MdfError> {
        let block = bytes_from(bytes, self.conversion_addr, 24)?;
        let mut conversion = ConversionBlock::from_bytes(block)?;
        let _ = conversion.resolve_formula(bytes);
        Ok(conversion)
    }

    /// Address of the channel's unit in the file `bytes`: its own, else the one
    /// its conversion states (0: none).
    pub(crate) fn unit_address(&self, bytes: &[u8]) -> u64 {
        match self.unit_addr {
            0 => slice_at(bytes, self.conversion_addr, CC_UNIT_END).map_or(0, conversion_unit_link),
            own => own,
        }
    }

    /// The channel's conversion, parsed now when [`conversion`](Self::conversion)
    /// was left empty (the file's channels share more conversion data than is
    /// loaded when it is opened).
    pub(crate) fn load_conversion(&self, bytes: &[u8]) -> Result<Option<Cow<'_, ConversionBlock>>, MdfError> {
        match &self.conversion {
            Some(conversion) => Ok(Some(Cow::Borrowed(conversion))),
            None if self.conversion_addr != 0 => self.parse_conversion(bytes).map(|c| Some(Cow::Owned(c))),
            None => Ok(None),
        }
    }
}

/// The unit read for `channel`. One that only its conversion states is left
/// out when it is damaged; no value depends on it.
pub(crate) fn lenient_unit(
    channel: &ChannelBlock,
    unit: Result<Option<String>, MdfError>,
) -> Result<Option<String>, MdfError> {
    match unit {
        Err(MdfError::IOError(_) | MdfError::Http { .. }) => unit,
        Err(_) if channel.unit_addr == 0 => Ok(None),
        unit => unit,
    }
}

/// Bytes of a `##CC` block up to the end of its unit link.
pub(crate) const CC_UNIT_END: u64 = 40;

/// The unit link in the first [`CC_UNIT_END`] bytes of a `##CC` block, 0 when
/// there is none.
pub(crate) fn conversion_unit_link(block: &[u8]) -> u64 {
    match BlockHeader::from_bytes(block) {
        Ok(header) if header.id == "##CC" && header.links_nr >= 2 => {
            u64::from_le_bytes(block[32..40].try_into().expect("8 bytes"))
        }
        _ => 0,
    }
}

impl Default for ChannelBlock {
    fn default() -> Self {
        let header = BlockHeader {
            id: String::from("##CN"),
            reserved0: 0,
            block_len: 160,
            links_nr: 8,
        };

        ChannelBlock {
            header,
            next_ch_addr: 0,
            component_addr: 0,
            name_addr: 0,
            source_addr: 0,
            conversion_addr: 0,
            data: 0,
            unit_addr: 0,
            comment_addr: 0,
            channel_type: 0,
            sync_type: 0,
            data_type: DataType::UnsignedIntegerLE,
            bit_offset: 0,
            byte_offset: 0,
            bit_count: 0,
            flags: 0,
            pos_invalidation_bit: 0,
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
            name: None,
            conversion: None,
        }
    }
}
