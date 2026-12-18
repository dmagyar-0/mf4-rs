use byteorder::{ByteOrder, LittleEndian};
use crate::blocks::common::BlockHeader;
use crate::error::MdfError;
use crate::blocks::common::BlockParse;

/// Represents an SIBLOCK (“##SI”) from the MDF4 file.
///
/// - Links:
///   • si_tx_name    LINK → TXBLOCK (source name)  
///   • si_tx_path    LINK → TXBLOCK (tool-specific path)  
///   • si_md_comment LINK → TXBLOCK/MDBLOCK (additional XML/text)
/// - Data:
///   • si_type      UINT8 (0=OTHER,1=ECU,2=BUS,3=I/O,4=TOOL,5=USER)  
///   • si_bus_type  UINT8 (0=NONE,1=OTHER,2=CAN,3=LIN,…,8=USB)  
///   • si_flags     UINT8 (bit 0 = simulated)  
///   • si_reserved  BYTE[5] (padding)
#[derive(Debug)]
pub struct SourceBlock {
    pub header:        BlockHeader,
    /// Link to a TXBLOCK containing the human-readable source name
    pub name_addr:     u64,
    /// Link to a TXBLOCK containing a tool-specific path/namespace
    pub path_addr:     u64,
    /// Link to TXBLOCK or MDBLOCK with extended comment/XML
    pub comment_addr:  u64,

    pub source_type:   u8,
    pub bus_type:      u8,
    pub flags:         u8,
    // 5 bytes reserved for 8-byte alignment
}

/// Size of an `##SI` block: header, three links, 8-byte data section.
pub const SOURCE_BLOCK_LEN: u64 = 56;

impl Default for SourceBlock {
    fn default() -> Self {
        SourceBlock {
            header: BlockHeader {
                id: "##SI".to_string(),
                reserved0: 0,
                block_len: SOURCE_BLOCK_LEN,
                links_nr: 3,
            },
            name_addr: 0,
            path_addr: 0,
            comment_addr: 0,
            source_type: 0,
            bus_type: 0,
            flags: 0,
        }
    }
}

impl SourceBlock {
    /// Serialize the block (56 bytes: header, the three links, type, bus
    /// type, flags and five reserved bytes).
    pub fn to_bytes(&self) -> Result<Vec<u8>, MdfError> {
        if self.header.id != "##SI" {
            return Err(MdfError::BlockSerializationError(format!(
                "SourceBlock must have ID '##SI', found '{}'",
                self.header.id
            )));
        }
        let header = BlockHeader { block_len: SOURCE_BLOCK_LEN, links_nr: 3, ..self.header.clone() };
        let mut buf = Vec::with_capacity(SOURCE_BLOCK_LEN as usize);
        buf.extend_from_slice(&header.to_bytes()?);
        buf.extend_from_slice(&self.name_addr.to_le_bytes());
        buf.extend_from_slice(&self.path_addr.to_le_bytes());
        buf.extend_from_slice(&self.comment_addr.to_le_bytes());
        buf.push(self.source_type);
        buf.push(self.bus_type);
        buf.push(self.flags);
        buf.extend_from_slice(&[0u8; 5]);
        debug_assert_eq!(buf.len() as u64, SOURCE_BLOCK_LEN);
        Ok(buf)
    }
}

impl BlockParse<'_> for SourceBlock {
    const ID: &'static str = "##SI";
    /// Parse an SIBLOCK from its raw bytes (starting at the “##SI…” header).
    fn from_bytes(bytes: &[u8]) -> Result<Self, MdfError> {

        let header = Self::parse_header(bytes)?;

        // Validate the buffer is long enough for the link section AND the
        // three data bytes that follow it, before reading anything.
        // (u64 arithmetic avoids overflow for absurd links_nr values.)
        let required = 24u64
            .saturating_add(header.links_nr.saturating_mul(8))
            .saturating_add(3);
        if (bytes.len() as u64) < required {
            return Err(MdfError::TooShortBuffer {
                actual:   bytes.len(),
                expected: usize::try_from(required).unwrap_or(usize::MAX),
                file:     file!(),
                line:     line!(),
            });
        }
        let link_count = header.links_nr as usize;

        // Link section: one LINK (u64 LE) per link_count (max 3 meaningful)
        let mut name_addr    = 0;
        let mut path_addr    = 0;
        let mut comment_addr = 0;
        for i in 0..link_count.min(3) {
            let off = 24 + i * 8;
            let link = LittleEndian::read_u64(&bytes[off..off + 8]);
            match i {
                0 => name_addr    = link,
                1 => path_addr    = link,
                2 => comment_addr = link,
                _ => {}
            }
        }

        // Data section immediately after all links:
        let data_start = 24 + link_count * 8;
        let source_type = bytes[data_start];
        let bus_type    = bytes[data_start + 1];
        let flags       = bytes[data_start + 2];
        // bytes [data_start+3 .. data_start+8] are reserved/padding

        Ok(SourceBlock {
            header,
            name_addr,
            path_addr,
            comment_addr,
            source_type,
            bus_type,
            flags,
        })
    }
}

/// Read an [`SIBLOCK`](SourceBlock) from the memory mapped file.
///
/// # Arguments
/// * `mmap` - The entire MDF file mapped into memory.
/// * `address` - File offset of the `##SI` block.
///
/// # Returns
/// The parsed [`SourceBlock`] or an [`MdfError`] if decoding fails.
pub fn read_source_block(mmap: &[u8], address: u64) -> Result<SourceBlock, MdfError> {

    let start = address as usize;
    if start.checked_add(24).is_none_or(|end| end > mmap.len()) {
        return Err(MdfError::TooShortBuffer {
            actual:   mmap.len(),
            expected: start.saturating_add(24),
            file:     file!(),
            line:     line!(),
        });
    }
    let header = BlockHeader::from_bytes(&mmap[start..start + 24])?;
    // We know the total length from the header:
    let total_len = header.block_len as usize;
    let end = start.checked_add(total_len).ok_or(MdfError::TooShortBuffer {
        actual:   mmap.len(),
        expected: usize::MAX,
        file:     file!(),
        line:     line!(),
    })?;
    if end > mmap.len() {
        return Err(MdfError::TooShortBuffer {
            actual:   mmap.len(),
            expected: end,
            file:     file!(),
            line:     line!(),
        });
    }
    let slice = &mmap[start..end];
    SourceBlock::from_bytes(slice)
}
