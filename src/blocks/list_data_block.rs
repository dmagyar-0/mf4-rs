use crate::blocks::common::BlockHeader;
use crate::blocks::common::BlockParse;
use crate::error::MdfError;

/// `ld_flags` bit 0: every data block holds the same number of samples
/// ([`ListDataBlock::equal_sample_count`]; the last may hold fewer).
pub const LD_FLAG_EQUAL_SAMPLE_COUNT: u32 = 1;
/// `ld_flags` bit 1: the list stores the first raw time value of each block.
pub const LD_FLAG_TIME_VALUES: u32 = 1 << 1;
/// `ld_flags` bit 2: the list stores the first raw angle value of each block.
pub const LD_FLAG_ANGLE_VALUES: u32 = 1 << 2;
/// `ld_flags` bit 3: the list stores the first raw distance value of each block.
pub const LD_FLAG_DISTANCE_VALUES: u32 = 1 << 3;
/// `ld_flags` bit 31: the list links an invalidation block (`##DI`) to every
/// data block. When clear the group stores no invalidation bits at all, so
/// every value is valid (MDF 4.2).
pub const LD_FLAG_INVALIDATION_PRESENT: u32 = 1 << 31;

/// LDBLOCK (MDF 4.2): list of the data blocks of a column-oriented channel
/// group.
///
/// Unlike a `##DL`, an `##LD` lists `##DV` blocks — the data bytes of each
/// record without record id or invalidation bytes — and, when
/// [`LD_FLAG_INVALIDATION_PRESENT`] is set, one `##DI` block per `##DV` holding
/// the matching invalidation bytes. Block sizes are given in **samples**
/// (records), not bytes.
#[derive(Debug, Clone)]
pub struct ListDataBlock {
    pub header: BlockHeader,
    /// Next `##LD` of the chain (0 = none).
    pub next: u64,
    /// The `##DV` (or `##DZ`) data blocks, in order.
    pub data_links: Vec<u64>,
    /// The `##DI` (or `##DZ`) invalidation blocks, one per data block; empty
    /// unless [`LD_FLAG_INVALIDATION_PRESENT`] is set. A NIL link means the
    /// block's values are all valid.
    pub invalidation_links: Vec<u64>,
    pub flags: u32,
    /// Samples per block (all but the last), with [`LD_FLAG_EQUAL_SAMPLE_COUNT`].
    pub equal_sample_count: Option<u64>,
    /// Index of each block's first sample, without [`LD_FLAG_EQUAL_SAMPLE_COUNT`].
    pub sample_offsets: Option<Vec<u64>>,
}

impl BlockParse<'_> for ListDataBlock {
    const ID: &'static str = "##LD";

    fn from_bytes(bytes: &[u8]) -> Result<Self, MdfError> {
        let header = Self::parse_header(bytes)?;
        // Every field must lie inside this block, not just inside the slice
        // (which may run on into the next block).
        let bytes = &bytes[..usize::try_from(header.block_len).unwrap_or(usize::MAX).min(bytes.len())];
        let short = |expected: u64| MdfError::TooShortBuffer {
            actual: bytes.len(),
            expected: usize::try_from(expected).unwrap_or(usize::MAX),
            file: file!(),
            line: line!(),
        };
        let links_end = header
            .links_nr
            .checked_mul(8)
            .and_then(|l| l.checked_add(24))
            .ok_or_else(|| short(u64::MAX))?;
        let fixed_end = links_end.checked_add(8).ok_or_else(|| short(u64::MAX))?;
        if (bytes.len() as u64) < fixed_end || header.block_len < fixed_end {
            return Err(short(fixed_end));
        }
        let u64_at = |o: usize| u64::from_le_bytes(bytes[o..o + 8].try_into().unwrap());
        let links_end = links_end as usize;
        let flags = u32::from_le_bytes(bytes[links_end..links_end + 4].try_into().unwrap());
        let count = u32::from_le_bytes(bytes[links_end + 4..links_end + 8].try_into().unwrap()) as u64;
        let with_inval = flags & LD_FLAG_INVALIDATION_PRESENT != 0;
        let needed_links = 1 + count * if with_inval { 2 } else { 1 };
        if header.links_nr < needed_links {
            return Err(MdfError::BlockSerializationError(format!(
                "##LD lists {count} data blocks but has only {} links",
                header.links_nr
            )));
        }
        let link = |i: u64| u64_at(24 + i as usize * 8);
        let next = link(0);
        let data_links: Vec<u64> = (1..=count).map(link).collect();
        let invalidation_links: Vec<u64> = if with_inval {
            (count + 1..=2 * count).map(link).collect()
        } else {
            Vec::new()
        };

        let mut off = fixed_end;
        let (equal_sample_count, sample_offsets) = if flags & LD_FLAG_EQUAL_SAMPLE_COUNT != 0 {
            if (bytes.len() as u64) < off + 8 {
                return Err(short(off + 8));
            }
            let n = u64_at(off as usize);
            off += 8;
            (Some(n), None)
        } else {
            let end = off.saturating_add(count.saturating_mul(8));
            if (bytes.len() as u64) < end {
                return Err(short(end));
            }
            let offsets = (0..count).map(|i| u64_at((off + i * 8) as usize)).collect();
            off = end;
            (None, Some(offsets))
        };
        // Time / angle / distance values follow; they are not needed to read
        // the data, but must fit in the block.
        let extra = [LD_FLAG_TIME_VALUES, LD_FLAG_ANGLE_VALUES, LD_FLAG_DISTANCE_VALUES]
            .iter()
            .filter(|&&f| flags & f != 0)
            .count() as u64;
        let end = off.saturating_add(extra.saturating_mul(count.saturating_mul(8)));
        if (bytes.len() as u64) < end {
            return Err(short(end));
        }
        Ok(ListDataBlock {
            header,
            next,
            data_links,
            invalidation_links,
            flags,
            equal_sample_count,
            sample_offsets,
        })
    }
}

impl ListDataBlock {
    /// An equal-sample-count list of `data_links` (`##DV`) holding
    /// `samples_per_block` samples each (the last may hold fewer), with one
    /// `##DI` per data block when `invalidation_links` is given.
    pub fn new_equal(data_links: Vec<u64>, invalidation_links: Option<Vec<u64>>, samples_per_block: u64) -> Self {
        let mut flags = LD_FLAG_EQUAL_SAMPLE_COUNT;
        let invalidation_links = match invalidation_links {
            Some(links) => {
                flags |= LD_FLAG_INVALIDATION_PRESENT;
                links
            }
            None => Vec::new(),
        };
        let links_nr = 1 + data_links.len() as u64 + invalidation_links.len() as u64;
        let header = BlockHeader {
            id: "##LD".to_string(),
            reserved0: 0,
            block_len: Self::equal_len(data_links.len() as u64, !invalidation_links.is_empty()),
            links_nr,
        };
        ListDataBlock {
            header,
            next: 0,
            data_links,
            invalidation_links,
            flags,
            equal_sample_count: Some(samples_per_block),
            sample_offsets: None,
        }
    }

    /// Size in bytes of an equal-sample-count `##LD` listing `blocks` data
    /// blocks (and as many `##DI` when `with_invalidation`).
    pub fn equal_len(blocks: u64, with_invalidation: bool) -> u64 {
        let links = 1 + blocks * if with_invalidation { 2 } else { 1 };
        24 + links * 8 + 4 + 4 + 8
    }

    /// Whether the list links `##DI` invalidation blocks.
    pub fn has_invalidation(&self) -> bool {
        self.flags & LD_FLAG_INVALIDATION_PRESENT != 0
    }

    /// Serialize this LDBLOCK (equal sample count or sample offsets; time,
    /// angle and distance values are not written).
    pub fn to_bytes(&self) -> Result<Vec<u8>, MdfError> {
        let n = self.data_links.len();
        let with_inval = self.has_invalidation();
        if with_inval && self.invalidation_links.len() != n {
            return Err(MdfError::BlockSerializationError(format!(
                "##LD with invalidation needs one ##DI per data block ({} for {n})",
                self.invalidation_links.len()
            )));
        }
        if self.flags & (LD_FLAG_TIME_VALUES | LD_FLAG_ANGLE_VALUES | LD_FLAG_DISTANCE_VALUES) != 0 {
            return Err(MdfError::BlockSerializationError(
                "writing ##LD time/angle/distance values is not supported".to_string(),
            ));
        }
        let links_nr = 1 + n as u64 + if with_inval { n as u64 } else { 0 };
        let mut data = Vec::with_capacity(16 + n * 8);
        data.extend_from_slice(&self.flags.to_le_bytes());
        data.extend_from_slice(&(n as u32).to_le_bytes());
        if self.flags & LD_FLAG_EQUAL_SAMPLE_COUNT != 0 {
            data.extend_from_slice(&self.equal_sample_count.unwrap_or(0).to_le_bytes());
        } else {
            let offsets = self.sample_offsets.as_deref().unwrap_or(&[]);
            if offsets.len() != n {
                return Err(MdfError::BlockSerializationError(format!(
                    "##LD needs one sample offset per data block ({} for {n})",
                    offsets.len()
                )));
            }
            for o in offsets {
                data.extend_from_slice(&o.to_le_bytes());
            }
        }
        let block_len = 24 + links_nr * 8 + data.len() as u64;
        let header = BlockHeader {
            id: "##LD".to_string(),
            reserved0: 0,
            block_len,
            links_nr,
        };
        let mut buf = Vec::with_capacity(block_len as usize);
        buf.extend_from_slice(&header.to_bytes()?);
        buf.extend_from_slice(&self.next.to_le_bytes());
        for l in self
            .data_links
            .iter()
            .chain(if with_inval { &self.invalidation_links[..] } else { &[] })
        {
            buf.extend_from_slice(&l.to_le_bytes());
        }
        buf.extend_from_slice(&data);
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_with_and_without_invalidation() {
        for inval in [None, Some(vec![300, 400])] {
            let ld = ListDataBlock::new_equal(vec![100, 200], inval.clone(), 7);
            let bytes = ld.to_bytes().unwrap();
            assert_eq!(bytes.len() as u64, ld.header.block_len);
            assert_eq!(bytes.len() as u64, ListDataBlock::equal_len(2, inval.is_some()));
            let back = ListDataBlock::from_bytes(&bytes).unwrap();
            assert_eq!(back.data_links, vec![100, 200]);
            assert_eq!(back.invalidation_links, inval.unwrap_or_default());
            assert_eq!(back.equal_sample_count, Some(7));
            assert_eq!(back.has_invalidation(), back.flags & (1 << 31) != 0);
        }
    }

    #[test]
    fn refuses_too_few_links() {
        let mut bytes = ListDataBlock::new_equal(vec![100], None, 3).to_bytes().unwrap();
        // Claim three data blocks.
        let at = 24 + 2 * 8 + 4;
        bytes[at..at + 4].copy_from_slice(&3u32.to_le_bytes());
        assert!(ListDataBlock::from_bytes(&bytes).is_err());
    }
}
