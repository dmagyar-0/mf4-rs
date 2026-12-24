//! `##CA` channel array block (MDF 4.1 §6.20).
//!
//! An array channel is a `##CN` whose `cn_composition` link points at a
//! `##CA` block. The block gives the array's shape (`ca_dim_size`) and, for
//! the **CN template** storage type, how its elements are laid out inside the
//! record: element `(i_1, …, i_D)` starts at
//! `cn_byte_offset + Σ i_k · f_k` bytes and uses invalidation bit
//! `cn_inval_bit_pos + Σ i_k · g_k`, where the factors `f_k` / `g_k` are built
//! from `ca_byte_offset_base` / `ca_inval_bit_pos_base` and the dimension
//! sizes — row-major (last index fastest) by default, column-major when the
//! "inverse layout" flag is set.
//!
//! mf4-rs exposes such an array as one ordinary scalar channel per element,
//! named like asammdf names them (`Name[i]`, `Name[i][j]`, …), see
//! [`ChannelArrayBlock::element_channels`].

use byteorder::{ByteOrder, LittleEndian};

use crate::blocks::channel_block::ChannelBlock;
use crate::blocks::common::{BlockHeader, BlockParse};
use crate::error::MdfError;

/// `ca_type` 0: plain array.
pub const CA_TYPE_ARRAY: u8 = 0;
/// `ca_storage` 0: the elements are stored in the parent channel's record.
pub const CA_STORAGE_CN_TEMPLATE: u8 = 0;

/// `ca_flags` bit 0: the dimension sizes are dynamic (given by other channels).
pub const CA_FLAG_DYNAMIC_SIZE: u32 = 1 << 0;
/// `ca_flags` bit 1: input quantity links present.
pub const CA_FLAG_INPUT_QUANTITY: u32 = 1 << 1;
/// `ca_flags` bit 2: output quantity link present.
pub const CA_FLAG_OUTPUT_QUANTITY: u32 = 1 << 2;
/// `ca_flags` bit 3: comparison quantity link present.
pub const CA_FLAG_COMPARISON_QUANTITY: u32 = 1 << 3;
/// `ca_flags` bit 4: axis conversions present.
pub const CA_FLAG_AXIS: u32 = 1 << 4;
/// `ca_flags` bit 5: fixed axis values stored in the block.
pub const CA_FLAG_FIXED_AXIS: u32 = 1 << 5;
/// `ca_flags` bit 6: column-major ("inverse") element layout.
pub const CA_FLAG_INVERSE_LAYOUT: u32 = 1 << 6;

/// Arrays with more elements than this are not expanded into element
/// channels (they keep reading as their first element, as before).
pub const MAX_EXPANDED_ELEMENTS: u64 = 1 << 16;

/// Element channels one file may expand to in total, so that a small file whose
/// many channels share one large array cannot fill the memory. Both walks
/// (`mdf_file`, `reader_walk`) use one budget per file, in file order, and so
/// expand the same arrays; an array beyond it stays one channel.
///
/// Elements that have a record byte of their own are free: the file stores
/// them. The others share bytes (or belong to a compressed or empty group).
pub(crate) struct ElementBudget {
    shared: u64,
    /// Record bytes the groups still to come can store.
    stored: u64,
    /// Record bytes of the current group no element was charged to.
    group: u64,
}

impl ElementBudget {
    pub(crate) fn new(file_size: u64) -> Self {
        ElementBudget {
            shared: (file_size / 64).max(1 << 20),
            stored: file_size,
            group: 0,
        }
    }

    /// Start a channel group with records of `record_bytes` bytes.
    pub(crate) fn start_group(&mut self, record_bytes: u32) {
        self.group = self.stored.min(record_bytes as u64);
        self.stored -= self.group;
    }

    /// [`ChannelArrayBlock::element_channels`] within the budget.
    pub(crate) fn expand(
        &mut self,
        array: &ChannelArrayBlock,
        channel: &ChannelBlock,
        name: &str,
        record_bytes: u32,
    ) -> Option<Vec<ChannelBlock>> {
        // Every element holds a copy of the name and the attachment links.
        let each = 1 + name.len() as u64 / 256 + channel.attachment_addrs.len() as u64 / 32;
        let cost = array.element_count().saturating_mul(each);
        let own = cost.min(self.group);
        let shared = self.shared.checked_sub(cost - own)?;
        let elements = array.element_channels(channel, name, record_bytes)?;
        self.group -= own;
        self.shared = shared;
        Some(elements)
    }
}

/// `##CA` blocks longer than this are not read (their channel is left
/// unexpanded): a real block — links, dimensions, axis values — is far
/// smaller, and the bound keeps a forged `block_len` from driving a huge
/// read. Shared by the mmap walk and the range-reader walk so both expand
/// exactly the same arrays.
pub const MAX_BLOCK_LEN: u64 = 1 << 20;

/// A parsed `##CA` block.
#[derive(Debug, Clone)]
pub struct ChannelArrayBlock {
    pub header: BlockHeader,
    /// `ca_composition`: a nested `##CA` (array of arrays) or `##CN`
    /// (array of structures), 0 when none.
    pub composition_addr: u64,
    /// Every link after `ca_composition`, in file order (data, dynamic size,
    /// quantity, axis conversion and axis links, depending on the flags).
    pub links: Vec<u64>,
    /// `ca_type`: 0 array, 1 scaling axis, 2 look-up, 3 interval axis,
    /// 4 classification result.
    pub array_type: u8,
    /// `ca_storage`: 0 CN template, 1 CG template, 2 DG template.
    pub storage: u8,
    /// `ca_flags`.
    pub flags: u32,
    /// `ca_byte_offset_base` (signed).
    pub byte_offset_base: i32,
    /// `ca_inval_bit_pos_base`.
    pub inval_bit_pos_base: u32,
    /// `ca_dim_size`, one entry per dimension.
    pub dim_sizes: Vec<u64>,
    /// `ca_axis_value` (fixed axis flag only): Σ dim sizes values.
    pub axis_values: Vec<f64>,
    /// `ca_cycle_count` (CG / DG template only): Π dim sizes values.
    pub cycle_counts: Vec<u64>,
}

impl Default for ChannelArrayBlock {
    fn default() -> Self {
        ChannelArrayBlock {
            header: BlockHeader {
                id: "##CA".to_string(),
                reserved0: 0,
                block_len: 0,
                links_nr: 1,
            },
            composition_addr: 0,
            links: Vec::new(),
            array_type: CA_TYPE_ARRAY,
            storage: CA_STORAGE_CN_TEMPLATE,
            flags: 0,
            byte_offset_base: 0,
            inval_bit_pos_base: 0,
            dim_sizes: Vec::new(),
            axis_values: Vec::new(),
            cycle_counts: Vec::new(),
        }
    }
}

fn too_short(actual: usize, expected: usize) -> MdfError {
    MdfError::TooShortBuffer {
        actual,
        expected,
        file: file!(),
        line: line!(),
    }
}

impl BlockParse<'_> for ChannelArrayBlock {
    const ID: &'static str = "##CA";

    fn from_bytes(bytes: &[u8]) -> Result<Self, MdfError> {
        let header = Self::parse_header(bytes)?;
        let block_len = usize::try_from(header.block_len).unwrap_or(usize::MAX);
        let links_nr = usize::try_from(header.links_nr).unwrap_or(usize::MAX);
        if links_nr == 0 {
            return Err(MdfError::BlockSerializationError(
                "##CA block without its ca_composition link".to_string(),
            ));
        }
        let data_start = links_nr
            .checked_mul(8)
            .and_then(|l| l.checked_add(24))
            .ok_or_else(|| too_short(bytes.len(), usize::MAX))?;
        let fixed_end = data_start
            .checked_add(16)
            .ok_or_else(|| too_short(bytes.len(), usize::MAX))?;
        if block_len < fixed_end {
            return Err(MdfError::BlockSerializationError(format!(
                "##CA block_len {block_len} is shorter than its {fixed_end}-byte link and fixed data sections"
            )));
        }
        // The whole block must be present: a truncated one is not parsed from
        // whatever bytes happen to follow.
        if bytes.len() < block_len {
            return Err(too_short(bytes.len(), block_len));
        }
        let bytes = &bytes[..block_len];

        let mut all_links = (0..links_nr).map(|i| LittleEndian::read_u64(&bytes[24 + i * 8..32 + i * 8]));
        let composition_addr = all_links.next().unwrap_or(0);
        let links: Vec<u64> = all_links.collect();

        let d = &bytes[data_start..];
        let array_type = d[0];
        let storage = d[1];
        let ndim = LittleEndian::read_u16(&d[2..4]) as usize;
        let flags = LittleEndian::read_u32(&d[4..8]);
        let byte_offset_base = LittleEndian::read_i32(&d[8..12]);
        let inval_bit_pos_base = LittleEndian::read_u32(&d[12..16]);

        let mut pos = fixed_end;
        let read_u64s = |n: usize, pos: &mut usize| -> Result<Vec<u64>, MdfError> {
            let end = n
                .checked_mul(8)
                .and_then(|b| b.checked_add(*pos))
                .ok_or_else(|| too_short(bytes.len(), usize::MAX))?;
            if end > bytes.len() {
                return Err(too_short(bytes.len(), end));
            }
            let out = (0..n)
                .map(|i| LittleEndian::read_u64(&bytes[*pos + i * 8..*pos + i * 8 + 8]))
                .collect();
            *pos = end;
            Ok(out)
        };
        let dim_sizes = read_u64s(ndim, &mut pos)?;
        let sum: u64 = dim_sizes.iter().fold(0u64, |a, &b| a.saturating_add(b));
        let product: u64 = dim_sizes.iter().fold(1u64, |a, &b| a.saturating_mul(b));

        let axis_values = if flags & CA_FLAG_FIXED_AXIS != 0 {
            let n = usize::try_from(sum).map_err(|_| too_short(bytes.len(), usize::MAX))?;
            read_u64s(n, &mut pos)?.into_iter().map(f64::from_bits).collect()
        } else {
            Vec::new()
        };
        let cycle_counts = if storage >= 1 {
            // Some writers omit the cycle counts; read what the block holds.
            let available = (bytes.len() - pos) / 8;
            let n = usize::try_from(product).unwrap_or(usize::MAX).min(available);
            read_u64s(n, &mut pos)?
        } else {
            Vec::new()
        };

        Ok(ChannelArrayBlock {
            header,
            composition_addr,
            links,
            array_type,
            storage,
            flags,
            byte_offset_base,
            inval_bit_pos_base,
            dim_sizes,
            axis_values,
            cycle_counts,
        })
    }
}

impl ChannelArrayBlock {
    /// Number of dimensions (`ca_ndim`).
    pub fn ndim(&self) -> usize {
        self.dim_sizes.len()
    }

    /// Total number of elements (product of the dimension sizes).
    pub fn element_count(&self) -> u64 {
        self.dim_sizes.iter().fold(1u64, |a, &b| a.saturating_mul(b))
    }

    /// Serialise the block. `header.block_len` / `links_nr` are recomputed.
    pub fn to_bytes(&self) -> Result<Vec<u8>, MdfError> {
        let ndim = u16::try_from(self.dim_sizes.len())
            .map_err(|_| MdfError::BlockSerializationError("too many array dimensions".to_string()))?;
        let links_nr = 1 + self.links.len();
        let len = 24
            + 8 * links_nr
            + 16
            + 8 * self.dim_sizes.len()
            + 8 * self.axis_values.len()
            + 8 * self.cycle_counts.len();
        let header = BlockHeader {
            id: "##CA".to_string(),
            reserved0: 0,
            block_len: len as u64,
            links_nr: links_nr as u64,
        };
        let mut out = Vec::with_capacity(len);
        out.extend_from_slice(&header.to_bytes()?);
        out.extend_from_slice(&self.composition_addr.to_le_bytes());
        for l in &self.links {
            out.extend_from_slice(&l.to_le_bytes());
        }
        out.push(self.array_type);
        out.push(self.storage);
        out.extend_from_slice(&ndim.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.byte_offset_base.to_le_bytes());
        out.extend_from_slice(&self.inval_bit_pos_base.to_le_bytes());
        for d in &self.dim_sizes {
            out.extend_from_slice(&d.to_le_bytes());
        }
        for v in &self.axis_values {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for c in &self.cycle_counts {
            out.extend_from_slice(&c.to_le_bytes());
        }
        Ok(out)
    }

    /// The per-dimension factors for a base step: `f_D = base`,
    /// `f_k = d_{k+1} · f_{k+1}` (row-major), or `f_1 = base`,
    /// `f_k = d_{k-1} · f_{k-1}` with the inverse-layout flag (column-major).
    fn factors(&self, base: i64) -> Option<Vec<i64>> {
        let n = self.dim_sizes.len();
        let mut f = vec![0i64; n];
        let mut step = base;
        let order: Box<dyn Iterator<Item = usize>> = if self.flags & CA_FLAG_INVERSE_LAYOUT != 0 {
            Box::new(0..n)
        } else {
            Box::new((0..n).rev())
        };
        for k in order {
            f[k] = step;
            step = step.checked_mul(i64::try_from(self.dim_sizes[k]).ok()?)?;
        }
        Some(f)
    }

    /// Expand an array channel into one scalar channel per element.
    ///
    /// `channel` is the array's `##CN` block (whose `cn_composition` links to
    /// this block), `name` its name and `record_bytes` the channel group's
    /// data bytes per record (`cg_data_bytes`, without record id). Elements
    /// are returned in row-major index order (`Name[0][0]`, `Name[0][1]`, …),
    /// whatever the storage layout; each one is a copy of `channel` with its
    /// own `byte_offset`, `pos_invalidation_bit` and name (in
    /// [`ChannelBlock::name`]), and no composition link.
    ///
    /// Returns `None` — the channel is then left as it is — for arrays this
    /// mapping does not describe: storage other than CN template, dynamic
    /// sizes, nested compositions, channels that are not fixed-length data
    /// channels, more than [`MAX_EXPANDED_ELEMENTS`] elements, or elements
    /// that would lie outside the record.
    pub fn element_channels(&self, channel: &ChannelBlock, name: &str, record_bytes: u32) -> Option<Vec<ChannelBlock>> {
        if self.storage != CA_STORAGE_CN_TEMPLATE
            || self.flags & CA_FLAG_DYNAMIC_SIZE != 0
            || self.composition_addr != 0
            || channel.channel_type != 0
            || self.dim_sizes.is_empty()
        {
            return None;
        }
        let count = self.element_count();
        if count == 0 || count > MAX_EXPANDED_ELEMENTS {
            return None;
        }
        let value_bytes = (channel.bit_offset as u64 + channel.bit_count as u64).div_ceil(8) as i64;
        if value_bytes == 0 {
            return None;
        }
        // A zero byte-offset base would put every element on the first one;
        // read it as packed elements, as mdflib does.
        let byte_base = if self.byte_offset_base == 0 {
            value_bytes
        } else {
            self.byte_offset_base as i64
        };
        let byte_f = self.factors(byte_base)?;
        let inval_f = self.factors(self.inval_bit_pos_base as i64)?;

        let ndim = self.dim_sizes.len();
        let mut index = vec![0u64; ndim];
        let mut out = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let mut byte_offset = channel.byte_offset as i64;
            let mut inval = channel.pos_invalidation_bit as i64;
            for k in 0..ndim {
                byte_offset += index[k] as i64 * byte_f[k];
                inval += index[k] as i64 * inval_f[k];
            }
            if byte_offset < 0 || byte_offset + value_bytes > record_bytes as i64 {
                return None;
            }
            let mut element = channel.clone();
            element.component_addr = 0;
            element.byte_offset = u32::try_from(byte_offset).ok()?;
            element.pos_invalidation_bit = u32::try_from(inval).ok()?;
            let mut element_name = String::with_capacity(name.len() + 4 * ndim);
            element_name.push_str(name);
            for i in &index {
                element_name.push('[');
                element_name.push_str(&i.to_string());
                element_name.push(']');
            }
            element.name = Some(element_name);
            out.push(element);

            // Next index, last dimension fastest.
            for k in (0..ndim).rev() {
                index[k] += 1;
                if index[k] < self.dim_sizes[k] {
                    break;
                }
                index[k] = 0;
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(byte_offset: u32, bits: u32) -> ChannelBlock {
        ChannelBlock {
            byte_offset,
            bit_count: bits,
            pos_invalidation_bit: 5,
            ..Default::default()
        }
    }

    #[test]
    fn round_trip() {
        let ca = ChannelArrayBlock {
            dim_sizes: vec![2, 3],
            byte_offset_base: 4,
            inval_bit_pos_base: 1,
            flags: CA_FLAG_FIXED_AXIS,
            axis_values: vec![1.0, 2.0, 10.0, 20.0, 30.0],
            ..Default::default()
        };
        let bytes = ca.to_bytes().unwrap();
        let back = ChannelArrayBlock::from_bytes(&bytes).unwrap();
        assert_eq!(back.dim_sizes, vec![2, 3]);
        assert_eq!(back.axis_values, ca.axis_values);
        assert_eq!(back.byte_offset_base, 4);
        assert_eq!(back.to_bytes().unwrap(), bytes);
    }

    #[test]
    fn row_major_offsets_and_names() {
        let ca = ChannelArrayBlock {
            dim_sizes: vec![2, 3],
            byte_offset_base: 2,
            inval_bit_pos_base: 1,
            ..Default::default()
        };
        let els = ca.element_channels(&channel(10, 16), "M", 22).unwrap();
        let got: Vec<(String, u32, u32)> = els
            .iter()
            .map(|e| (e.name.clone().unwrap(), e.byte_offset, e.pos_invalidation_bit))
            .collect();
        assert_eq!(
            got,
            vec![
                ("M[0][0]".into(), 10, 5),
                ("M[0][1]".into(), 12, 6),
                ("M[0][2]".into(), 14, 7),
                ("M[1][0]".into(), 16, 8),
                ("M[1][1]".into(), 18, 9),
                ("M[1][2]".into(), 20, 10),
            ]
        );
        // One byte short of the last element: not expanded.
        assert!(ca.element_channels(&channel(10, 16), "M", 21).is_none());
    }

    #[test]
    fn column_major_offsets() {
        let ca = ChannelArrayBlock {
            dim_sizes: vec![2, 3],
            byte_offset_base: 2,
            flags: CA_FLAG_INVERSE_LAYOUT,
            ..Default::default()
        };
        let els = ca.element_channels(&channel(0, 16), "M", 12).unwrap();
        let offsets: Vec<u32> = els.iter().map(|e| e.byte_offset).collect();
        // [i][j] at 2*i + 4*j
        assert_eq!(offsets, vec![0, 4, 8, 2, 6, 10]);
        assert!(els.iter().all(|e| e.pos_invalidation_bit == 5));
    }

    #[test]
    fn malformed_blocks_are_errors_not_panics() {
        let good = ChannelArrayBlock {
            dim_sizes: vec![3],
            ..Default::default()
        }
        .to_bytes()
        .unwrap();
        // A link count whose link section ends just below usize::MAX: the
        // fixed-section end must not overflow.
        let mut huge_links = good.clone();
        huge_links[16..24].copy_from_slice(&((1u64 << 61) - 4).to_le_bytes());
        assert!(ChannelArrayBlock::from_bytes(&huge_links).is_err());
        // A truncated block (block_len beyond the bytes given) is refused.
        assert!(ChannelArrayBlock::from_bytes(&good[..good.len() - 1]).is_err());
        // A block_len shorter than the fixed sections is refused.
        let mut short = good.clone();
        short[8..16].copy_from_slice(&40u64.to_le_bytes());
        assert!(ChannelArrayBlock::from_bytes(&short).is_err());
        // More dimensions than the block holds.
        let mut ndim = good;
        ndim[24 + 8 + 2..24 + 8 + 4].copy_from_slice(&1000u16.to_le_bytes());
        assert!(ChannelArrayBlock::from_bytes(&ndim).is_err());
    }

    #[test]
    fn unsupported_arrays_are_left_alone() {
        let ch = channel(0, 8);
        let cg = ChannelArrayBlock {
            dim_sizes: vec![3],
            storage: 1,
            ..Default::default()
        };
        assert!(cg.element_channels(&ch, "A", 100).is_none());
        let dynamic = ChannelArrayBlock {
            dim_sizes: vec![3],
            flags: CA_FLAG_DYNAMIC_SIZE,
            ..Default::default()
        };
        assert!(dynamic.element_channels(&ch, "A", 100).is_none());
        let nested = ChannelArrayBlock {
            dim_sizes: vec![3],
            composition_addr: 64,
            ..Default::default()
        };
        assert!(nested.element_channels(&ch, "A", 100).is_none());
    }
}
