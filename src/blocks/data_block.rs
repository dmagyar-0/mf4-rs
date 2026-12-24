use crate::blocks::common::BlockParse;
use crate::blocks::common::{BlockHeader, data_body};
use crate::error::MdfError;

#[derive(Debug, Clone)]
pub struct DataBlock<'a> {
    pub header: BlockHeader,
    pub data: &'a [u8],
}

impl<'a> BlockParse<'a> for DataBlock<'a> {
    const ID: &'static str = "##DT";
    /// Parse a DTBLOCK or DVBLOCK from the given byte slice.
    ///
    /// Both `##DT` (record data) and `##DV` (sample data of a column-oriented
    /// group) blocks share the same layout: a 24-byte header followed by raw
    /// data. Any other block id is rejected.
    ///
    /// The slice must contain at least the number of bytes specified by the
    /// block length in the header. Only a reference to the data portion is
    /// stored to avoid unnecessary allocations.
    fn from_bytes(bytes: &'a [u8]) -> Result<Self, MdfError> {
        let header = BlockHeader::from_bytes(bytes)?;
        if header.id != "##DT" && header.id != "##DV" && header.id != "##DI" {
            return Err(MdfError::BlockIDError {
                actual: header.id.clone(),
                expected: "##DT / ##DV / ##DI".to_string(),
            });
        }

        let data = data_body(&header, bytes)?;
        Ok(Self { header, data })
    }
}
impl<'a> DataBlock<'a> {
    /// Iterate over raw records of fixed size.
    /// If the data block contains padding at the end, it’s your caller’s responsibility to trim that.
    ///
    /// # Arguments
    /// * `record_size` - Size in bytes of one record (including record ID)
    ///
    /// # Returns
    /// An iterator yielding each raw record slice.
    pub fn records(&self, record_size: usize) -> impl Iterator<Item = &'a [u8]> {
        self.data.chunks_exact(record_size)
    }
}
