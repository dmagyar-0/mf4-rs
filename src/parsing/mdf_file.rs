use crate::error::MdfError;
use crate::parsing::raw_data_group::RawDataGroup;
use crate::parsing::raw_channel_group::RawChannelGroup;
use crate::parsing::raw_channel::RawChannel;
use crate::blocks::{
    common::{BlockParse, CopyBudget, block_at, bytes_from, read_string_block},
    channel_array_block::{self, ChannelArrayBlock, ElementBudget},
    channel_block::ChannelBlock,
    channel_group_block::ChannelGroupBlock,
    data_group_block::DataGroupBlock,
    header_block::HeaderBlock,
    identification_block::IdentificationBlock,
};

#[derive(Debug)]
pub struct MdfFile {
    pub identification: IdentificationBlock,
    pub header: HeaderBlock,
    pub data_groups: Vec<RawDataGroup>,
    /// Backing byte store. On native targets this is a memory-mapped file;
    /// on wasm32 (and when using `parse_from_bytes`) it is an owned `Vec<u8>`.
    #[cfg(not(target_arch = "wasm32"))]
    pub mmap: memmap2::Mmap,
    #[cfg(target_arch = "wasm32")]
    pub mmap: Vec<u8>,
}

impl MdfFile {
    /// Error if any channel group keeps its master in another channel group
    /// (MDF 4.2 remote master, as in column-oriented files): `operation`
    /// (cut / merge) works per group and would lose or misplace the time axis.
    pub(crate) fn reject_remote_masters(&self, operation: &str) -> Result<(), MdfError> {
        let remote = self.data_groups.iter().flat_map(|dg| &dg.channel_groups).any(|cg| {
            cg.block.master_cg_addr != 0
                || cg.block.flags & crate::blocks::channel_group_block::CG_FLAG_REMOTE_MASTER != 0
        });
        if remote {
            return Err(MdfError::BlockSerializationError(format!(
                "{operation} does not support files whose channel groups use a remote master \
                 (MDF 4.2 column-oriented files); convert the source file instead"
            )));
        }
        Ok(())
    }

    /// Parse an MDF file from a given file path.
    ///
    /// The file must not be modified or truncated while it is in use: an outside
    /// write can change values already handed out, and a truncation can terminate
    /// the process (`SIGBUS`). Replacing the file (writing a new one and renaming
    /// it) is safe. `parse_from_bytes` maps nothing.
    ///
    /// Not available on `wasm32-unknown-unknown`; use [`parse_from_bytes`] instead.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn parse_from_file(path: &str) -> Result<Self, MdfError> {
        let mmap = crate::mapping::map(&std::fs::File::open(path)?)?;
        Self::parse_from_slice(&mmap[..]).map(|(identification, header, data_groups)| Self {
            identification,
            header,
            data_groups,
            mmap,
        })
    }

    /// Parse an MDF file from an owned byte buffer.
    ///
    /// On native targets the bytes are copied into an anonymous memory mapping
    /// so that the rest of the codebase can continue to use `Mmap` references.
    /// On `wasm32-unknown-unknown` the `Vec<u8>` is stored directly.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn parse_from_bytes(data: Vec<u8>) -> Result<Self, MdfError> {
        use memmap2::MmapMut;
        let mut mmap_mut = MmapMut::map_anon(data.len())?;
        mmap_mut.copy_from_slice(&data);
        let mmap = mmap_mut.make_read_only()?;
        Self::parse_from_slice(&mmap[..]).map(|(identification, header, data_groups)| Self {
            identification,
            header,
            data_groups,
            mmap,
        })
    }

    /// Parse an MDF file from an owned byte buffer (WASM entry point).
    #[cfg(target_arch = "wasm32")]
    pub fn parse_from_bytes(data: Vec<u8>) -> Result<Self, MdfError> {
        let (identification, header, data_groups) = Self::parse_from_slice(&data)?;
        Ok(Self {
            identification,
            header,
            data_groups,
            mmap: data,
        })
    }

    /// Core parsing logic that operates on a plain byte slice.
    fn parse_from_slice(
        data: &[u8],
    ) -> Result<(IdentificationBlock, HeaderBlock, Vec<RawDataGroup>), MdfError> {
        // The identification block (64 bytes) is immediately followed by the
        // header block (104 bytes); anything shorter cannot be an MDF file.
        if data.len() < 168 {
            return Err(MdfError::TooShortBuffer {
                actual:   data.len(),
                expected: 168,
                file:     file!(),
                line:     line!(),
            });
        }
        let identification = IdentificationBlock::from_bytes(&data[0..64])?;
        let header = HeaderBlock::from_bytes(&data[64..64 + 104])?;

        let mut element_budget = ElementBudget::new(data.len() as u64);
        let mut conversion_budget = CopyBudget::new(data.len() as u64);
        let mut data_groups = Vec::new();
        let mut dg_addr = header.first_dg_addr;
        let mut visited_dg = std::collections::HashSet::new();
        while dg_addr != 0 {
            if !visited_dg.insert(dg_addr) {
                return Err(MdfError::BlockLinkError(format!(
                    "cycle detected in data group linked list at address {:#x}",
                    dg_addr
                )));
            }
            let data_group_block = DataGroupBlock::from_bytes(bytes_from(data, dg_addr, 64)?)?;
            let next_dg_addr = data_group_block.next_dg_addr;

            let mut next_cg_addr = data_group_block.first_cg_addr;
            let mut raw_channel_groups = Vec::new();
            let mut visited_cg = std::collections::HashSet::new();
            while next_cg_addr != 0 {
                if !visited_cg.insert(next_cg_addr) {
                    return Err(MdfError::BlockLinkError(format!(
                        "cycle detected in channel group linked list at address {:#x}",
                        next_cg_addr
                    )));
                }
                let cg_addr = next_cg_addr;
                let channel_group_block = ChannelGroupBlock::from_bytes(bytes_from(data, cg_addr, 104)?)?;
                next_cg_addr = channel_group_block.next_cg_addr;
                element_budget.start_group(channel_group_block.samples_byte_nr);
                let channels = expand_array_channels(
                    channel_group_block.read_channels_within(data, &mut conversion_budget)?,
                    data,
                    channel_group_block.samples_byte_nr,
                    &mut element_budget,
                    &mut conversion_budget,
                )?;

                let raw_channels: Vec<RawChannel> = channels
                    .into_iter()
                    .map(|channel_block| RawChannel { block: channel_block })
                    .collect();

                raw_channel_groups.push(RawChannelGroup {
                    addr: cg_addr,
                    block: channel_group_block,
                    raw_channels,
                });
            }
            data_groups.push(RawDataGroup {
                block: data_group_block,
                channel_groups: raw_channel_groups,
            });

            dg_addr = next_dg_addr;
        }

        Ok((identification, header, data_groups))
    }
}

/// Replace every array channel (a `##CN` whose composition is a `##CA` the
/// element mapping describes) with one scalar channel per element; see
/// [`ChannelArrayBlock::element_channels`]. Other channels pass through.
///
/// An array whose `##CA` block cannot be read (link outside the file,
/// truncated or malformed block, longer than
/// [`channel_array_block::MAX_BLOCK_LEN`]) or whose name cannot be read is
/// left as one channel, exactly as `reader_walk::read_array_elements` does:
/// the file still opens, and a name error is reported by the lookup that
/// reaches it.
fn expand_array_channels(
    channels: Vec<ChannelBlock>,
    data: &[u8],
    record_bytes: u32,
    budget: &mut ElementBudget,
    conversions: &mut CopyBudget,
) -> Result<Vec<ChannelBlock>, MdfError> {
    if channels.iter().all(|c| c.component_addr == 0) {
        return Ok(channels);
    }
    let mut out = Vec::with_capacity(channels.len());
    for mut channel in channels {
        match array_elements(&mut channel, data, record_bytes, budget, conversions) {
            Some(elements) => out.extend(elements),
            None => out.push(channel),
        }
    }
    Ok(out)
}

fn array_elements(
    channel: &mut ChannelBlock,
    data: &[u8],
    record_bytes: u32,
    budget: &mut ElementBudget,
    conversions: &mut CopyBudget,
) -> Option<Vec<ChannelBlock>> {
    if channel.component_addr == 0 {
        return None;
    }
    let (header, block) = block_at(data, channel.component_addr).ok()?;
    if header.id != "##CA" || header.block_len > channel_array_block::MAX_BLOCK_LEN {
        return None;
    }
    let ca = ChannelArrayBlock::from_bytes(block).ok()?;
    let name = read_string_block(data, channel.name_addr).ok()?.unwrap_or_default();
    // Every element gets a copy of the conversion.
    if let Some(conversion) = &channel.conversion
        && !conversions.take(conversion.own_size().saturating_mul(ca.element_count()))
    {
        channel.conversion = None;
    }
    budget.expand(&ca, channel, &name, record_bytes)
}
