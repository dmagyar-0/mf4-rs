//! `##AT` attachment block (MDF 4.1 §6.11).
//!
//! An attachment is a file that is either *embedded* in the MDF file (its
//! bytes stored at the end of the `##AT` block, optionally zlib-compressed) or
//! *referenced* (only its file name is stored). Attachments are chained from
//! the `##HD` block (`hd_at_first`) via `at_at_next`.
//!
//! ```text
//! header (24) | at_at_next | at_tx_filename | at_tx_mimetype | at_md_comment |
//! at_flags u16 | at_creator_index u16 | reserved 4 | at_md5_checksum [16] |
//! at_original_size u64 | at_embedded_size u64 | at_embedded_data [embedded_size]
//! ```

use byteorder::{ByteOrder, LittleEndian};

use crate::blocks::common::{BlockHeader, BlockParse};
use crate::error::MdfError;

/// `at_flags` bit 0: the data is embedded in the block.
pub const AT_FLAG_EMBEDDED: u16 = 1;
/// `at_flags` bit 1: the embedded data is zlib-compressed (only valid with bit 0).
pub const AT_FLAG_COMPRESSED: u16 = 1 << 1;
/// `at_flags` bit 2: `at_md5_checksum` holds the MD5 of the original data.
pub const AT_FLAG_MD5_VALID: u16 = 1 << 2;

/// Number of links an `##AT` block defines (next, file name, MIME type, comment).
pub const AT_LINKS: u64 = 4;
/// Size of the fixed data section before the embedded payload.
pub const AT_FIXED_DATA: u64 = 40;

/// Parsed `##AT` block (without its embedded payload).
#[derive(Debug, Clone)]
pub struct AttachmentBlock {
    pub header: BlockHeader,
    pub next_at_addr: u64,
    pub file_name_addr: u64,
    pub mime_type_addr: u64,
    pub comment_addr: u64,
    pub flags: u16,
    pub creator_index: u16,
    pub md5: [u8; 16],
    pub original_size: u64,
    pub embedded_size: u64,
}

impl BlockParse<'_> for AttachmentBlock {
    const ID: &'static str = "##AT";

    /// Parse the block's header, links and fixed data section. `bytes` must
    /// hold at least [`fixed_len`](Self::fixed_len) bytes; the payload is not
    /// needed.
    fn from_bytes(bytes: &[u8]) -> Result<Self, MdfError> {
        let header = Self::parse_header(bytes)?;
        let fixed_len = Self::fixed_len(&header)?;
        if (bytes.len() as u64) < fixed_len {
            return Err(MdfError::TooShortBuffer {
                actual: bytes.len(),
                expected: fixed_len as usize,
                file: file!(),
                line: line!(),
            });
        }
        let link = |i: usize| LittleEndian::read_u64(&bytes[24 + i * 8..32 + i * 8]);
        let d = 24 + header.links_nr as usize * 8;
        let mut md5 = [0u8; 16];
        md5.copy_from_slice(&bytes[d + 8..d + 24]);
        let block = AttachmentBlock {
            next_at_addr: link(0),
            file_name_addr: link(1),
            mime_type_addr: link(2),
            comment_addr: link(3),
            flags: LittleEndian::read_u16(&bytes[d..d + 2]),
            creator_index: LittleEndian::read_u16(&bytes[d + 2..d + 4]),
            md5,
            original_size: LittleEndian::read_u64(&bytes[d + 24..d + 32]),
            embedded_size: LittleEndian::read_u64(&bytes[d + 32..d + 40]),
            header,
        };
        // The payload must fit inside the block.
        if block.embedded_size > block.header.block_len - fixed_len {
            return Err(MdfError::BlockSerializationError(format!(
                "##AT block declares {} embedded bytes but only has room for {}",
                block.embedded_size,
                block.header.block_len - fixed_len
            )));
        }
        Ok(block)
    }
}

impl AttachmentBlock {
    /// Length of the header, links and fixed data section — the offset of the
    /// embedded payload inside the block. Errors when the block is too short
    /// to hold them or declares fewer than four links.
    pub fn fixed_len(header: &BlockHeader) -> Result<u64, MdfError> {
        header
            .links_nr
            .checked_mul(8)
            .and_then(|l| l.checked_add(24 + AT_FIXED_DATA))
            .filter(|&len| header.links_nr >= AT_LINKS && len <= header.block_len)
            .ok_or_else(|| {
                MdfError::BlockSerializationError(format!(
                    "##AT block with {} links and length {} is malformed",
                    header.links_nr, header.block_len
                ))
            })
    }

    /// Offset of the embedded payload relative to the block start.
    pub fn payload_offset(&self) -> u64 {
        24 + self.header.links_nr * 8 + AT_FIXED_DATA
    }

    /// The data is stored inside the file.
    pub fn is_embedded(&self) -> bool {
        self.flags & AT_FLAG_EMBEDDED != 0
    }

    /// The embedded data is zlib-compressed.
    pub fn is_compressed(&self) -> bool {
        self.is_embedded() && self.flags & AT_FLAG_COMPRESSED != 0
    }

    /// The MD5 checksum is valid.
    pub fn has_md5(&self) -> bool {
        self.flags & AT_FLAG_MD5_VALID != 0
    }

    /// Serialize an `##AT` block with the given links, fields and payload.
    /// `header`'s length and link count are recomputed (four links).
    pub fn to_bytes(&self, payload: &[u8]) -> Result<Vec<u8>, MdfError> {
        if payload.len() as u64 != self.embedded_size {
            return Err(MdfError::BlockSerializationError(format!(
                "##AT payload is {} bytes but embedded_size is {}",
                payload.len(),
                self.embedded_size
            )));
        }
        let block_len = 24 + AT_LINKS * 8 + AT_FIXED_DATA + payload.len() as u64;
        let header = BlockHeader {
            id: "##AT".to_string(),
            reserved0: 0,
            block_len,
            links_nr: AT_LINKS,
        };
        let mut out = Vec::with_capacity(block_len as usize);
        out.extend_from_slice(&header.to_bytes()?);
        for link in [
            self.next_at_addr,
            self.file_name_addr,
            self.mime_type_addr,
            self.comment_addr,
        ] {
            out.extend_from_slice(&link.to_le_bytes());
        }
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.creator_index.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&self.md5);
        out.extend_from_slice(&self.original_size.to_le_bytes());
        out.extend_from_slice(&self.embedded_size.to_le_bytes());
        out.extend_from_slice(payload);
        Ok(out)
    }
}

impl Default for AttachmentBlock {
    fn default() -> Self {
        AttachmentBlock {
            header: BlockHeader {
                id: "##AT".to_string(),
                reserved0: 0,
                block_len: 24 + AT_LINKS * 8 + AT_FIXED_DATA,
                links_nr: AT_LINKS,
            },
            next_at_addr: 0,
            file_name_addr: 0,
            mime_type_addr: 0,
            comment_addr: 0,
            flags: 0,
            creator_index: 0,
            md5: [0; 16],
            original_size: 0,
            embedded_size: 0,
        }
    }
}
