//! Reading `##SI` source blocks into [`SourceInfo`].

use crate::blocks::common::{BlockHeader, BlockParse, read_string_block, read_string_block_via_reader};
use crate::blocks::source_block::{SourceBlock, read_source_block};
use crate::error::MdfError;
use crate::index::ByteRangeReader;

/// The contract's source type, re-exported here where it used to live.
pub use crate::types::SourceInfo;

impl SourceInfo {
    fn from_block(sb: &SourceBlock, name: Option<String>, path: Option<String>, comment: Option<String>) -> Self {
        SourceInfo {
            name,
            path,
            comment,
            source_type: Self::source_type_name(sb.source_type).to_string(),
            bus_type: Self::bus_type_name(sb.bus_type).to_string(),
            simulated: sb.flags & 1 != 0,
        }
    }

    /// Parse a source information block from the memory mapped file.
    ///
    /// # Arguments
    /// * `mmap` - The memory mapped MDF file
    /// * `address` - File offset of the SIBLOCK (0 if not present)
    ///
    /// # Returns
    /// `Ok(Some(SourceInfo))` if a block was found, `Ok(None)` if the address
    /// was zero, or an [`MdfError`] when parsing fails.
    pub fn from_mmap(mmap: &[u8], address: u64) -> Result<Option<Self>, MdfError> {
        // 0 means “no SIBLOCK”
        if address == 0 {
            return Ok(None);
        }
        let sb: SourceBlock = read_source_block(mmap, address)?;
        let name = read_string_block(mmap, sb.name_addr)?;
        let path = read_string_block(mmap, sb.path_addr)?;
        let comment = read_string_block(mmap, sb.comment_addr)?;
        Ok(Some(Self::from_block(&sb, name, path, comment)))
    }

    /// [`from_mmap`](Self::from_mmap) for the metadata calls: a source block
    /// that cannot be read is reported as no source (sources are
    /// descriptive — a broken one must not hide the channel).
    pub(crate) fn lenient(mmap: &[u8], address: u64) -> Option<Self> {
        Self::from_mmap(mmap, address).ok().flatten()
    }

    /// Read a source block through a [`ByteRangeReader`] (index builds).
    ///
    /// Like [`lenient`](Self::lenient), a block that is not a readable `##SI`
    /// gives `Ok(None)`; only an I/O failure (which a retry may cure) is an
    /// error. A probing reader records the ranges it misses and gets `None`
    /// until a later pass supplies them.
    pub(crate) fn via_reader<R>(reader: &mut R, address: u64, file_size: u64) -> Result<Option<Self>, MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        match Self::try_via_reader(reader, address, file_size) {
            Ok(info) => Ok(info),
            Err(MdfError::IOError(e)) => Err(MdfError::IOError(e)),
            Err(_) => Ok(None),
        }
    }

    fn try_via_reader<R>(reader: &mut R, address: u64, file_size: u64) -> Result<Option<Self>, MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        let inside = |len: u64| address.checked_add(len).is_some_and(|end| end <= file_size);
        if address == 0 || !inside(24) {
            return Ok(None);
        }
        let Some(header_bytes) = reader.read_range_optional(address, 24)? else {
            return Ok(None);
        };
        let header = BlockHeader::from_bytes(&header_bytes)?;
        if header.id != SourceBlock::ID || !inside(header.block_len) {
            return Ok(None);
        }
        let Some(bytes) = reader.read_range_optional(address, header.block_len)? else {
            return Ok(None);
        };
        let sb = SourceBlock::from_bytes(&bytes)?;
        // A text link reaching past the file end fails the whole source, as
        // `read_string_block` does on the mmap path (so every reader agrees),
        // and is refused before it is read: a probing reader could never get
        // bytes past the end, and its build would not finish.
        let mut text = |addr: u64| -> Result<Option<String>, MdfError> {
            if addr == 0 {
                return Ok(None);
            }
            let past_end = |len: u64| MdfError::TooShortBuffer {
                actual: file_size as usize,
                expected: addr.saturating_add(len) as usize,
                file: file!(),
                line: line!(),
            };
            if !addr.checked_add(24).is_some_and(|end| end <= file_size) {
                return Err(past_end(24));
            }
            let Some(header) = reader.read_range_optional(addr, 24)? else {
                return Ok(None);
            };
            let header = BlockHeader::from_bytes(&header)?;
            if matches!(header.id.as_str(), "##TX" | "##MD")
                && !addr.checked_add(header.block_len).is_some_and(|end| end <= file_size)
            {
                return Err(past_end(header.block_len));
            }
            read_string_block_via_reader(reader, addr)
        };
        let name = text(sb.name_addr)?;
        let path = text(sb.path_addr)?;
        let comment = text(sb.comment_addr)?;
        Ok(Some(Self::from_block(&sb, name, path, comment)))
    }
}
