// src/blocks/file_history_block.rs
//! `##FH` file history block (MDF 4.1 §6.4).
//!
//! The header's `hd_fh_first` link starts a chain of `##FH` blocks; the
//! specification requires at least one. Each entry records when the file was
//! created or changed, and its `##MD` comment (`<FHcomment>`) names the tool
//! that did it.

use byteorder::{ByteOrder, LittleEndian};

use crate::blocks::common::{BlockHeader, BlockParse};
use crate::error::MdfError;

/// Size of an MDF 4 `##FH` block: 24-byte header, two links, 16-byte data.
pub const FILE_HISTORY_BLOCK_LEN: u64 = 56;

#[derive(Debug, Clone)]
pub struct FileHistoryBlock {
    pub header: BlockHeader,
    /// `fh_fh_next`: next history entry (0 = last).
    pub next_fh_addr: u64,
    /// `fh_md_comment`: `##MD` block holding the `<FHcomment>` XML.
    pub comment_addr: u64,
    /// `fh_time_ns`: time of the change, ns since the Unix epoch.
    pub time_ns: u64,
    /// `fh_tz_offset_min`
    pub tz_offset_min: i16,
    /// `fh_dst_offset_min`
    pub dst_offset_min: i16,
    /// `fh_time_flags` (bit 0: local time, bit 1: offsets valid)
    pub time_flags: u8,
}

impl Default for FileHistoryBlock {
    fn default() -> Self {
        Self {
            header: BlockHeader {
                id: "##FH".to_string(),
                reserved0: 0,
                block_len: FILE_HISTORY_BLOCK_LEN,
                links_nr: 2,
            },
            next_fh_addr: 0,
            comment_addr: 0,
            time_ns: 0,
            tz_offset_min: 0,
            dst_offset_min: 0,
            time_flags: 0,
        }
    }
}

impl FileHistoryBlock {
    /// Serialise to the 56-byte MDF 4 layout.
    pub fn to_bytes(&self) -> Result<Vec<u8>, MdfError> {
        if self.header.id != "##FH" {
            return Err(MdfError::BlockSerializationError(format!(
                "FileHistoryBlock must have ID '##FH', found '{}'",
                self.header.id
            )));
        }
        let header = BlockHeader {
            block_len: FILE_HISTORY_BLOCK_LEN,
            links_nr: 2,
            ..self.header.clone()
        };
        let mut buf = Vec::with_capacity(FILE_HISTORY_BLOCK_LEN as usize);
        buf.extend_from_slice(&header.to_bytes()?);
        buf.extend_from_slice(&self.next_fh_addr.to_le_bytes());
        buf.extend_from_slice(&self.comment_addr.to_le_bytes());
        buf.extend_from_slice(&self.time_ns.to_le_bytes());
        buf.extend_from_slice(&self.tz_offset_min.to_le_bytes());
        buf.extend_from_slice(&self.dst_offset_min.to_le_bytes());
        buf.push(self.time_flags);
        buf.extend_from_slice(&[0u8; 3]); // fh_reserved
        debug_assert_eq!(buf.len() as u64, FILE_HISTORY_BLOCK_LEN);
        Ok(buf)
    }
}

impl BlockParse<'_> for FileHistoryBlock {
    const ID: &'static str = "##FH";

    fn from_bytes(bytes: &[u8]) -> Result<Self, MdfError> {
        let header = Self::parse_header(bytes)?;
        let expected = FILE_HISTORY_BLOCK_LEN as usize;
        if bytes.len() < expected {
            return Err(MdfError::TooShortBuffer {
                actual: bytes.len(),
                expected,
                file: file!(),
                line: line!(),
            });
        }
        Ok(Self {
            header,
            next_fh_addr: LittleEndian::read_u64(&bytes[24..32]),
            comment_addr: LittleEndian::read_u64(&bytes[32..40]),
            time_ns: LittleEndian::read_u64(&bytes[40..48]),
            tz_offset_min: LittleEndian::read_i16(&bytes[48..50]),
            dst_offset_min: LittleEndian::read_i16(&bytes[50..52]),
            time_flags: bytes[52],
        })
    }
}

/// The `<FHcomment>` XML of an `##FH` entry written by mf4-rs: `text`
/// describes the change; the tool fields name mf4-rs and its version.
pub fn file_history_comment(text: &str) -> String {
    format!(
        "<FHcomment xmlns=\"http://www.asam.net/mdf/v4\">\n\
         <TX>{}</TX>\n\
         <tool_id>mf4-rs</tool_id>\n\
         <tool_vendor>mf4-rs</tool_vendor>\n\
         <tool_version>{}</tool_version>\n\
         </FHcomment>",
        xml_escape(text),
        env!("CARGO_PKG_VERSION")
    )
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Current time in ns since the Unix epoch (0 where no clock is available:
/// `wasm32` without the `wasm` feature).
pub(crate) fn now_ns() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
    }
    #[cfg(all(target_arch = "wasm32", feature = "wasm"))]
    {
        (js_sys::Date::now() * 1e6) as u64
    }
    #[cfg(all(target_arch = "wasm32", not(feature = "wasm")))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let fh = FileHistoryBlock {
            next_fh_addr: 0x100,
            comment_addr: 0x200,
            time_ns: 1_700_000_000_000_000_000,
            tz_offset_min: 60,
            dst_offset_min: -60,
            time_flags: 2,
            ..Default::default()
        };
        let bytes = fh.to_bytes().unwrap();
        assert_eq!(bytes.len(), 56);
        let back = FileHistoryBlock::from_bytes(&bytes).unwrap();
        assert_eq!(back.to_bytes().unwrap(), bytes);
        assert_eq!(back.next_fh_addr, 0x100);
        assert_eq!(back.comment_addr, 0x200);
        assert_eq!(back.time_ns, fh.time_ns);
        assert_eq!((back.tz_offset_min, back.dst_offset_min, back.time_flags), (60, -60, 2));
    }

    #[test]
    fn comment_names_tool_and_version() {
        let xml = file_history_comment("a < b & c");
        assert!(xml.contains("<TX>a &lt; b &amp; c</TX>"));
        assert!(xml.contains("<tool_id>mf4-rs</tool_id>"));
        assert!(xml.contains(&format!("<tool_version>{}</tool_version>", env!("CARGO_PKG_VERSION"))));
    }
}
