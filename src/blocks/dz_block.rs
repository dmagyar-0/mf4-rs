//! Compressed data: `##DZ` (MDF 4.1 §6.25) and `##HL` (§6.23) blocks.
//!
//! A `##DZ` block stands in for one data block (`##DT`, `##SD`, `##RD`, and in
//! MDF 4.2 `##DV` / `##DI` / `##RV` / `##RI`) whose data section was
//! compressed with zlib (`deflate` in a zlib container), optionally after a
//! byte transposition that groups the n-th byte of every record together
//! (which compresses fixed-size records much better). A `##DL` list of
//! compressed blocks is reached through a `##HL` header block.
//!
//! ```text
//! ##DZ  24-byte header (no links)
//!       dz_org_block_type  CHAR[2]   "DT", "SD", "DV", "DI", ...
//!       dz_zip_type        UINT8     0 = deflate, 1 = transposition + deflate
//!       dz_reserved        BYTE
//!       dz_zip_parameter   UINT32    columns of the transposition (record size)
//!       dz_org_data_length UINT64    length of the original data section
//!       dz_data_length     UINT64    length of the compressed bytes below
//!       dz_data            BYTE[dz_data_length]
//!
//! ##HL  24-byte header, 1 link: hl_dl_first (first ##DL of the list)
//!       hl_flags  UINT16   bit 0: the ##DL lists are equal-length
//!       hl_zip_type UINT8  zip type of the ##DZ blocks
//!       hl_reserved BYTE[5]
//! ```

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;

use crate::blocks::common::{BlockHeader, BlockParse};
use crate::error::MdfError;
use crate::parallel;

/// `dz_zip_type`: plain deflate.
pub const ZIP_TYPE_DEFLATE: u8 = 0;
/// `dz_zip_type`: byte transposition followed by deflate.
pub const ZIP_TYPE_TRANSPOSE_DEFLATE: u8 = 1;

/// Length of a `##DZ` block before its compressed bytes (header + fixed
/// fields): reading this much is enough to learn what the block holds.
pub const DZ_HEADER_LEN: u64 = 48;

/// A `##DZ` block, borrowing its compressed bytes.
#[derive(Debug, Clone)]
pub struct DzBlock<'a> {
    pub header: BlockHeader,
    /// Id of the block it replaces without the `##` prefix (`"DT"`, `"SD"`, …).
    pub org_block_type: [u8; 2],
    pub zip_type: u8,
    /// Columns of the transposition (`zip_type` 1), usually the record size.
    pub zip_parameter: u32,
    /// Length of the original (uncompressed) data section.
    pub org_data_length: u64,
    /// The compressed bytes (`dz_data_length` of them).
    pub data: &'a [u8],
}

/// The fixed fields of a `##DZ` block (everything but the compressed bytes):
/// what an index build learns from the first [`DZ_HEADER_LEN`] bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DzInfo {
    pub org_block_type: [u8; 2],
    pub zip_type: u8,
    pub zip_parameter: u32,
    pub org_data_length: u64,
    pub data_length: u64,
}

impl DzInfo {
    /// Parse the fixed fields from the first [`DZ_HEADER_LEN`] bytes of a
    /// `##DZ` block.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, MdfError> {
        let header = BlockHeader::from_bytes(bytes)?;
        if header.id != "##DZ" {
            return Err(MdfError::BlockIDError {
                actual: header.id,
                expected: "##DZ".to_string(),
            });
        }
        if bytes.len() < DZ_HEADER_LEN as usize {
            return Err(MdfError::TooShortBuffer {
                actual: bytes.len(),
                expected: DZ_HEADER_LEN as usize,
                file: file!(),
                line: line!(),
            });
        }
        // A ##DZ block has no links, so its fixed fields start right after
        // the header (honour a non-zero link count anyway).
        let base = usize::try_from(header.links_nr.saturating_mul(8).saturating_add(24)).unwrap_or(usize::MAX);
        let fixed = bytes
            .get(base..base.saturating_add(24))
            .ok_or(MdfError::TooShortBuffer {
                actual: bytes.len(),
                expected: base.saturating_add(24),
                file: file!(),
                line: line!(),
            })?;
        let info = DzInfo {
            org_block_type: [fixed[0], fixed[1]],
            zip_type: fixed[2],
            zip_parameter: u32::from_le_bytes(fixed[4..8].try_into().unwrap()),
            org_data_length: u64::from_le_bytes(fixed[8..16].try_into().unwrap()),
            data_length: u64::from_le_bytes(fixed[16..24].try_into().unwrap()),
        };
        let end = (base as u64 + 24).checked_add(info.data_length);
        if end.is_none_or(|e| e > header.block_len) {
            return Err(MdfError::InvalidFile(format!(
                "##DZ block declares {} compressed bytes but is only {} bytes long",
                info.data_length, header.block_len
            )));
        }
        // Deflate cannot expand data more than ~1032:1, so a larger declared
        // original length is corrupt; refusing it here keeps every sum of
        // original lengths far from overflow.
        if info.org_data_length > info.data_length.saturating_mul(MAX_DEFLATE_RATIO).saturating_add(1024) {
            return Err(MdfError::InvalidFile(format!(
                "##DZ block declares {} original bytes for {} compressed bytes, more than deflate can produce",
                info.org_data_length, info.data_length
            )));
        }
        Ok(info)
    }

    /// The original block id with its `##` prefix (`"##DT"`, …).
    pub fn org_block_id(&self) -> String {
        format!("##{}", String::from_utf8_lossy(&self.org_block_type))
    }

    /// `Ok` if the block replaces one of `ids` (given with `##` prefix).
    pub fn expect_org(&self, ids: &[&str]) -> Result<(), MdfError> {
        let org = self.org_block_id();
        if ids.contains(&org.as_str()) {
            return Ok(());
        }
        Err(MdfError::BlockIDError {
            actual: format!("##DZ({org})"),
            expected: ids.join(" / "),
        })
    }
}

impl<'a> BlockParse<'a> for DzBlock<'a> {
    const ID: &'static str = "##DZ";

    fn from_bytes(bytes: &'a [u8]) -> Result<Self, MdfError> {
        let info = DzInfo::from_bytes(bytes)?;
        let header = BlockHeader::from_bytes(bytes)?;
        let start = usize::try_from(header.links_nr.saturating_mul(8).saturating_add(48)).unwrap_or(usize::MAX);
        let len = usize::try_from(info.data_length).unwrap_or(usize::MAX);
        let data = bytes
            .get(start..start.saturating_add(len))
            .ok_or(MdfError::TooShortBuffer {
                actual: bytes.len(),
                expected: start.saturating_add(len),
                file: file!(),
                line: line!(),
            })?;
        Ok(DzBlock {
            header,
            org_block_type: info.org_block_type,
            zip_type: info.zip_type,
            zip_parameter: info.zip_parameter,
            org_data_length: info.org_data_length,
            data,
        })
    }
}

impl DzBlock<'_> {
    /// The fixed fields of this block.
    pub fn info(&self) -> DzInfo {
        DzInfo {
            org_block_type: self.org_block_type,
            zip_type: self.zip_type,
            zip_parameter: self.zip_parameter,
            org_data_length: self.org_data_length,
            data_length: self.data.len() as u64,
        }
    }

    /// The original data section: inflated, then (zip type 1) transposed
    /// back. Fails unless it inflates to exactly `dz_org_data_length` bytes.
    pub fn decompress(&self) -> Result<Vec<u8>, MdfError> {
        decompress(&self.info(), self.data)
    }

    /// [`decompress`](Self::decompress) through the per-thread cache of
    /// recently inflated blocks.
    pub(crate) fn decompress_shared(&self) -> Result<Arc<[u8]>, MdfError> {
        decompress_shared(&self.info(), self.data)
    }
}

/// Upper bound of deflate's compression ratio (1032:1, rounded up).
pub(crate) const MAX_DEFLATE_RATIO: u64 = 1040;

/// Inflate the compressed bytes `data` of a `##DZ` block described by `info`
/// (see [`DzBlock::decompress`]).
pub fn decompress(info: &DzInfo, data: &[u8]) -> Result<Vec<u8>, MdfError> {
    let org_len = usize::try_from(info.org_data_length).map_err(|_| {
        MdfError::Unsupported(format!(
            "##DZ block declares {} original bytes, more than this platform can address",
            info.org_data_length
        ))
    })?;
    if !matches!(info.zip_type, ZIP_TYPE_DEFLATE | ZIP_TYPE_TRANSPOSE_DEFLATE) {
        return Err(MdfError::Unsupported(format!(
            "##DZ block uses unsupported zip type {} (only 0 = deflate and 1 = transposition + deflate are defined)",
            info.zip_type
        )));
    }
    // `data` can fill no more than this, whatever size the block declares.
    if info.org_data_length > (data.len() as u64).saturating_mul(MAX_DEFLATE_RATIO) {
        return Err(MdfError::InvalidFile(format!(
            "##DZ block does not inflate: {} bytes cannot hold the {org_len} it declares",
            data.len()
        )));
    }
    let mut out = vec![0; org_len];
    let length = miniz_oxide::inflate::decompress_slice_iter_to_slice(&mut out, std::iter::once(data), true, false)
        .map_err(|status| MdfError::InvalidFile(format!("##DZ block does not inflate: {status:?}")))?;
    out.truncate(length);
    if out.len() != org_len {
        return Err(MdfError::InvalidFile(format!(
            "##DZ block inflates to {} bytes but declares {}",
            out.len(),
            org_len
        )));
    }
    if info.zip_type == ZIP_TYPE_TRANSPOSE_DEFLATE {
        out = untranspose(&out, info.zip_parameter as usize);
    }
    Ok(out)
}

/// Blocks kept by [`decompress_shared`] (per thread).
const RECENT_BLOCKS: usize = 8;
/// Inflated bytes kept by [`decompress_shared`] (per thread); larger blocks
/// are not kept.
const RECENT_BYTES: usize = 64 << 20;

/// A recently inflated block: its fixed fields, compressed bytes and result.
type Recent = (DzInfo, Box<[u8]>, Arc<[u8]>);

thread_local! {
    static RECENT: RefCell<VecDeque<Recent>> = const { RefCell::new(VecDeque::new()) };
}

/// [`decompress`], sharing the result of the last few blocks this thread
/// inflated: a block is recognised by its compressed bytes (compared in
/// full), so a time-window search that probes single records, or several
/// channels read from one group, inflate each block once instead of once per
/// probe or channel.
pub(crate) fn decompress_shared(info: &DzInfo, data: &[u8]) -> Result<Arc<[u8]>, MdfError> {
    if let Some(out) = recall(info, data) {
        return Ok(out);
    }
    let out: Arc<[u8]> = decompress(info, data)?.into();
    remember(info, data, &out);
    Ok(out)
}

fn recall(info: &DzInfo, data: &[u8]) -> Option<Arc<[u8]>> {
    RECENT.with(|recent| {
        let mut recent = recent.borrow_mut();
        let i = recent.iter().position(|(i, raw, _)| i == info && **raw == *data)?;
        let entry = recent.remove(i)?;
        let out = entry.2.clone();
        recent.push_front(entry);
        Some(out)
    })
}

fn remember(info: &DzInfo, data: &[u8], out: &Arc<[u8]>) {
    if out.len() <= RECENT_BYTES / 4 {
        RECENT.with(|recent| {
            let mut recent = recent.borrow_mut();
            recent.push_front((*info, data.into(), out.clone()));
            while recent.len() > RECENT_BLOCKS
                || recent.iter().map(|(_, raw, d)| raw.len() + d.len()).sum::<usize>() > RECENT_BYTES
            {
                recent.pop_back();
            }
        });
    }
}

/// Inflated bytes that may wait in [`InflatedAhead`].
const AHEAD_BYTES: u64 = 64 << 20;

/// Consecutive `##DZ` blocks of a sequential pass, inflated a few at a time
/// on several cores. Each result carries the address of its compressed bytes,
/// so all blocks of a pass must lie in one buffer that outlives this.
pub(crate) struct InflatedAhead(VecDeque<(usize, Result<Arc<[u8]>, MdfError>)>);

impl InflatedAhead {
    pub(crate) fn new() -> Self {
        InflatedAhead(VecDeque::new())
    }

    /// The original data of `block`, the next of the pass. `following` gives
    /// the blocks after it that the pass will also ask for, in order. If it
    /// does not after all, only time is lost.
    pub(crate) fn next<'a, I: Iterator<Item = DzBlock<'a>>>(
        &mut self,
        block: &DzBlock<'a>,
        following: impl FnOnce() -> I,
    ) -> Result<Arc<[u8]>, MdfError> {
        let address = |data: &[u8]| data.as_ptr() as usize;
        while let Some((at, data)) = self.0.pop_front() {
            if at == address(block.data) {
                return data;
            }
        }
        if let Some(data) = recall(&block.info(), block.data) {
            return Ok(data);
        }
        // Inflating costs more than decoding, about a sample's worth per byte.
        let threads = parallel::threads(AHEAD_BYTES);
        let mut size = block.org_data_length;
        let mut blocks = vec![block.info()];
        let mut stored = vec![block.data];
        if threads > 1 {
            for next in following().take(threads - 1) {
                size = size.saturating_add(next.org_data_length);
                if size > AHEAD_BYTES {
                    break;
                }
                blocks.push(next.info());
                stored.push(next.data);
            }
        }
        let inflated = parallel::map(blocks.len(), size, |i| {
            decompress(&blocks[i], stored[i]).map(Arc::<[u8]>::from)
        });
        for ((info, data), out) in blocks.iter().zip(&stored).zip(&inflated) {
            if let Ok(out) = out {
                remember(info, data, out);
            }
        }
        self.0.extend(stored.iter().map(|data| address(data)).zip(inflated));
        self.0.pop_front().expect("one result per block").1
    }
}

/// Records whose bytes [`untranspose`] puts back at once.
const TILE_ROWS: usize = 512;

/// Undo the `##DZ` transposition: the first `rows · cols` bytes hold a
/// `rows × cols` matrix stored column by column (byte `c` of every record,
/// then byte `c + 1`, …); the remaining bytes were left as they were.
fn untranspose(data: &[u8], cols: usize) -> Vec<u8> {
    if cols <= 1 || data.len() < cols {
        return data.to_vec();
    }
    let rows = data.len() / cols;
    let body = rows * cols;
    let mut out = vec![0u8; data.len()];
    // A few hundred records at a time, so that their bytes stay in the cache
    // while every column adds one byte to each.
    for (tile, records) in out[..body].chunks_mut(TILE_ROWS.min(rows) * cols).enumerate() {
        for (c, column) in data[..body].chunks_exact(rows).enumerate() {
            let column = &column[tile * TILE_ROWS..];
            for (record, &byte) in records.chunks_exact_mut(cols).zip(column) {
                record[c] = byte;
            }
        }
    }
    out[body..].copy_from_slice(&data[body..]);
    out
}

/// The `##DZ` transposition of `data` (the inverse of [`untranspose`]).
fn transpose(data: &[u8], cols: usize) -> Vec<u8> {
    if cols <= 1 || data.len() < cols {
        return data.to_vec();
    }
    let rows = data.len() / cols;
    let body = rows * cols;
    let mut out = Vec::with_capacity(data.len());
    for c in 0..cols {
        out.extend((0..rows).map(|r| data[r * cols + c]));
    }
    out.extend_from_slice(&data[body..]);
    out
}

/// Serialise a `##DZ` block replacing a block `org_block_type` (`"DT"`, …)
/// whose data section is `data`. With `transpose_columns` (the record size)
/// the bytes are transposed before deflating (zip type 1). Not padded.
pub fn encode(org_block_type: [u8; 2], data: &[u8], transpose_columns: Option<u32>) -> Vec<u8> {
    let (zip_type, zip_parameter, payload) = match transpose_columns {
        Some(cols) if cols > 1 => (
            ZIP_TYPE_TRANSPOSE_DEFLATE,
            cols,
            miniz_oxide::deflate::compress_to_vec_zlib(&transpose(data, cols as usize), 6),
        ),
        _ => (ZIP_TYPE_DEFLATE, 0, miniz_oxide::deflate::compress_to_vec_zlib(data, 6)),
    };
    let header = BlockHeader {
        id: "##DZ".to_string(),
        reserved0: 0,
        block_len: DZ_HEADER_LEN + payload.len() as u64,
        links_nr: 0,
    };
    let mut out = Vec::with_capacity(header.block_len as usize);
    out.extend_from_slice(&header.to_bytes().expect("valid ##DZ header"));
    out.extend_from_slice(&org_block_type);
    out.push(zip_type);
    out.push(0);
    out.extend_from_slice(&zip_parameter.to_le_bytes());
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

/// A `##HL` block: the header of a `##DL` list of compressed blocks.
#[derive(Debug, Clone)]
pub struct HeaderListBlock {
    pub header: BlockHeader,
    /// First `##DL` block of the list.
    pub first_dl: u64,
    pub flags: u16,
    pub zip_type: u8,
}

impl BlockParse<'_> for HeaderListBlock {
    const ID: &'static str = "##HL";

    fn from_bytes(bytes: &[u8]) -> Result<Self, MdfError> {
        let header = Self::parse_header(bytes)?;
        if header.links_nr == 0 {
            return Err(MdfError::InvalidFile(
                "##HL block must have at least one link (hl_dl_first)".to_string(),
            ));
        }
        let data = usize::try_from(header.links_nr.saturating_mul(8).saturating_add(24)).unwrap_or(usize::MAX);
        let fixed = bytes
            .get(data..data.saturating_add(3))
            .ok_or(MdfError::TooShortBuffer {
                actual: bytes.len(),
                expected: data.saturating_add(3),
                file: file!(),
                line: line!(),
            })?;
        Ok(HeaderListBlock {
            first_dl: u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
            flags: u16::from_le_bytes([fixed[0], fixed[1]]),
            zip_type: fixed[2],
            header,
        })
    }
}

impl HeaderListBlock {
    /// Serialise a `##HL` block pointing at `first_dl` (40 bytes).
    pub fn to_bytes(&self) -> Result<Vec<u8>, MdfError> {
        let header = BlockHeader {
            id: "##HL".to_string(),
            reserved0: 0,
            block_len: 40,
            links_nr: 1,
        };
        let mut out = header.to_bytes()?;
        out.extend_from_slice(&self.first_dl.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.push(self.zip_type);
        out.extend_from_slice(&[0u8; 5]);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(data: &[u8], cols: Option<u32>) {
        let block = encode(*b"DT", data, cols);
        let dz = DzBlock::from_bytes(&block).unwrap();
        assert_eq!(dz.org_data_length, data.len() as u64);
        assert_eq!(dz.decompress().unwrap(), data);
        assert_eq!(DzInfo::from_bytes(&block[..48]).unwrap(), dz.info());
    }

    #[test]
    fn deflate_and_transposition_roundtrip() {
        let data: Vec<u8> = (0..1003u32).map(|i| (i * 7 % 251) as u8).collect();
        roundtrip(&data, None);
        for cols in [2, 3, 8, 13, 1003, 2000] {
            roundtrip(&data, Some(cols));
        }
        roundtrip(&[], None);
        roundtrip(&[], Some(8));
    }

    #[test]
    fn transposition_layout() {
        // Two 3-byte records: stored column by column, tail untouched.
        assert_eq!(transpose(&[1, 2, 3, 4, 5, 6, 7], 3), vec![1, 4, 2, 5, 3, 6, 7]);
        assert_eq!(untranspose(&[1, 4, 2, 5, 3, 6, 7], 3), vec![1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn untranspose_inverts_transpose_around_the_tile_size() {
        for rows in [1, TILE_ROWS - 1, TILE_ROWS, TILE_ROWS + 1, 3 * TILE_ROWS + 7] {
            for cols in [2, 5, 24] {
                let data: Vec<u8> = (0..rows * cols + cols - 1).map(|i| (i * 31 % 251) as u8).collect();
                assert_eq!(untranspose(&transpose(&data, cols), cols), data, "{rows} x {cols}");
            }
        }
    }

    #[test]
    fn refuses_bad_blocks() {
        let mut block = encode(*b"DT", &[9u8; 100], None);
        // Declared original length too small: inflating hits the limit.
        block[32..40].copy_from_slice(&50u64.to_le_bytes());
        assert!(DzBlock::from_bytes(&block).unwrap().decompress().is_err());
        // Declared original length too large.
        block[32..40].copy_from_slice(&500u64.to_le_bytes());
        assert!(DzBlock::from_bytes(&block).unwrap().decompress().is_err());
        // Original length beyond what deflate can produce: refused when parsed.
        block[32..40].copy_from_slice(&(u64::MAX - 50).to_le_bytes());
        assert!(DzBlock::from_bytes(&block).is_err());
        // A forged link count neither panics nor parses.
        let mut forged = encode(*b"DT", &[9u8; 100], None);
        forged[16..24].copy_from_slice(&(u64::MAX / 4).to_le_bytes());
        assert!(DzBlock::from_bytes(&forged).is_err());
        assert!(DzInfo::from_bytes(&forged).is_err());
        let mut hl = HeaderListBlock {
            header: BlockHeader::default(),
            first_dl: 64,
            flags: 0,
            zip_type: 0,
        }
        .to_bytes()
        .unwrap();
        hl[16..24].copy_from_slice(&(u64::MAX / 4).to_le_bytes());
        assert!(HeaderListBlock::from_bytes(&hl).is_err());
        // Unknown zip type.
        let mut block = encode(*b"DT", &[9u8; 100], None);
        block[26] = 7;
        assert!(DzBlock::from_bytes(&block).unwrap().decompress().is_err());
        // Compressed length past the block.
        let mut block = encode(*b"DT", &[9u8; 100], None);
        block[40..48].copy_from_slice(&10_000u64.to_le_bytes());
        assert!(DzBlock::from_bytes(&block).is_err());
        // Corrupt stream.
        let mut block = encode(*b"DT", &[9u8; 100], None);
        let n = block.len();
        block[n - 3] ^= 0xff;
        assert!(DzBlock::from_bytes(&block).unwrap().decompress().is_err());
    }

    #[test]
    fn shared_decompression_is_keyed_by_content() {
        let a = encode(*b"DT", &[1u8; 5000], None);
        let b = encode(*b"DT", &[2u8; 5000], None);
        let (a, b) = (DzBlock::from_bytes(&a).unwrap(), DzBlock::from_bytes(&b).unwrap());
        assert_eq!(&*a.decompress_shared().unwrap(), &[1u8; 5000][..]);
        assert_eq!(&*b.decompress_shared().unwrap(), &[2u8; 5000][..]);
        let again = a.decompress_shared().unwrap();
        assert!(Arc::ptr_eq(&again, &a.decompress_shared().unwrap()));
        assert_eq!(&*again, &[1u8; 5000][..]);
    }

    #[test]
    fn header_list_roundtrip() {
        let hl = HeaderListBlock {
            header: BlockHeader {
                id: "##HL".into(),
                reserved0: 0,
                block_len: 40,
                links_nr: 1,
            },
            first_dl: 0x1234,
            flags: 1,
            zip_type: 1,
        };
        let back = HeaderListBlock::from_bytes(&hl.to_bytes().unwrap()).unwrap();
        assert_eq!((back.first_dl, back.flags, back.zip_type), (0x1234, 1, 1));
    }
}
