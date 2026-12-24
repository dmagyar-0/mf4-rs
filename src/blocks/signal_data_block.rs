use crate::blocks::common::BlockParse;
use crate::blocks::common::{BlockHeader, data_body};
use crate::error::MdfError;

/// SDBLOCK: Signal Data Block (variable‐length signal values)
#[derive(Debug)]
pub struct SignalDataBlock<'a> {
    pub header: BlockHeader,
    /// The concatenated sequence of VLSD values:
    /// [u32 length][value bytes] … repeated, back‐to‐back.
    pub data: &'a [u8],
}

impl<'a> BlockParse<'a> for SignalDataBlock<'a> {
    const ID: &'static str = "##SD";
    fn from_bytes(bytes: &'a [u8]) -> Result<Self, MdfError> {
        // 1) Parse the common 24-byte block header
        let header = Self::parse_header(bytes)?;
        // 2) The rest is the VLSD stream: [u32 length][value bytes]…
        let data = data_body(&header, bytes)?;

        Ok(SignalDataBlock { header, data })
    }
}
