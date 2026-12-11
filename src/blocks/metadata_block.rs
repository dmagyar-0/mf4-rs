use crate::blocks::common::BlockHeader;
use crate::blocks::common::BlockParse;
use crate::error::MdfError;

#[derive(Debug)]
pub struct MetadataBlock {
    pub header: BlockHeader,
    pub xml: String,
}

impl BlockParse<'_> for MetadataBlock {
    const ID: &'static str = "##MD";
    fn from_bytes(bytes: &[u8]) -> Result<Self, MdfError> {

        let header = Self::parse_header(bytes)?;

        let data_len = (header.block_len as usize).saturating_sub(24);
        let expected_bytes = 24 + data_len;
        if bytes.len() < expected_bytes {
            return Err(MdfError::TooShortBuffer {
                actual:   bytes.len(),
                expected: expected_bytes,
                file:     file!(),
                line:     line!(),
            });
        }
        let data = &bytes[24..24 + data_len];

        let xml = String::from_utf8_lossy(data)
            .trim_matches('\0')
            .to_string();

        Ok(Self { header, xml })
    }
}

impl MetadataBlock {
    /// A `##MD` block holding `xml` (NUL-terminated, padded to 8 bytes).
    pub fn new(xml: &str) -> Self {
        let block_len = (24 + xml.len() as u64 + 1).div_ceil(8) * 8;
        Self {
            header: BlockHeader {
                id: "##MD".to_string(),
                reserved0: 0,
                block_len,
                links_nr: 0,
            },
            xml: xml.to_string(),
        }
    }

    /// Serialise the block: header, UTF-8 XML, NUL terminator, zero padding.
    pub fn to_bytes(&self) -> Result<Vec<u8>, MdfError> {
        if self.header.id != "##MD" {
            return Err(MdfError::BlockSerializationError(format!(
                "MetadataBlock must have ID '##MD', found '{}'",
                self.header.id
            )));
        }
        let block_len = (24 + self.xml.len() as u64 + 1).div_ceil(8) * 8;
        let header = BlockHeader { block_len, links_nr: 0, ..self.header.clone() };
        let mut buf = Vec::with_capacity(block_len as usize);
        buf.extend_from_slice(&header.to_bytes()?);
        buf.extend_from_slice(self.xml.as_bytes());
        buf.resize(block_len as usize, 0);
        Ok(buf)
    }
}
