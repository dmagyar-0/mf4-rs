use crate::error::MdfError;
use crate::parsing::raw_channel_group::RawChannelGroup;
use crate::parsing::record_stream::RecordSections;
use crate::blocks::{
    data_block::DataBlock,
    data_group_block::DataGroupBlock,
    data_list_block::DataListBlock,
    list_data_block::ListDataBlock,
    common::BlockHeader,
    common::BlockParse,
};

/// Where a data group keeps the invalidation bytes of its records.
pub(crate) enum Invalidation<'a> {
    /// At the end of every record (`##DT` / `##DL`), as `cg_inval_bytes`
    /// says.
    Inline,
    /// MDF 4.2 `##LD` with `##DI` blocks: apart from the data bytes, one
    /// `cg_inval_bytes` run per record across these blocks.
    Separate(Vec<DataBlock<'a>>),
    /// MDF 4.2 `##LD` without `##DI` blocks: no invalidation bytes are
    /// stored, so every value is valid.
    None,
}

#[derive(Debug)]
pub struct RawDataGroup {
    pub block: DataGroupBlock,
    pub channel_groups: Vec<RawChannelGroup>,
}
impl RawDataGroup {

    /// The records of channel group `cg` (one of this data group's), read as
    /// one continuous stream across all data blocks: records split between
    /// two blocks of a `##DL` list are reassembled.
    pub(crate) fn record_sections<'a>(
        &self,
        cg: &RawChannelGroup,
        mmap: &'a [u8],
    ) -> Result<RecordSections<'a>, MdfError> {
        let (blocks, invalidation) = self.storage(mmap)?;
        let data_size = self.block.record_id_len as usize + cg.block.samples_byte_nr as usize;
        let inval = cg.block.invalidation_bytes_nr as usize;
        Ok(match invalidation {
            Invalidation::Inline => RecordSections::new(blocks, data_size + inval),
            Invalidation::None => RecordSections::new(blocks, data_size),
            Invalidation::Separate(di) => {
                if data_size == 0 {
                    return Err(MdfError::BlockSerializationError(
                        "##LD with ##DI blocks but no data bytes per record is not supported".to_string(),
                    ));
                }
                // ##DI block i holds the invalidation bytes of ##DV block i.
                let paired = blocks.len() == di.len()
                    && blocks.iter().zip(&di).all(|(v, i)| {
                        v.data.len() / data_size == i.data.len() / inval.max(1)
                            && v.data.len() % data_size == 0
                            && i.data.len() % inval.max(1) == 0
                    });
                if !paired {
                    return Err(MdfError::BlockSerializationError(
                        "##LD ##DV and ##DI blocks do not hold the same records".to_string(),
                    ));
                }
                RecordSections::new(blocks, data_size).with_invalidation(RecordSections::new(di, inval))
            }
        })
    }

    /// Invalidation bytes each record of `cg` stores: `cg_inval_bytes`,
    /// except for an `##LD` list without `##DI` blocks, which stores none.
    pub(crate) fn stored_invalidation_bytes(&self, cg: &RawChannelGroup, mmap: &[u8]) -> Result<u32, MdfError> {
        Ok(match self.storage(mmap)?.1 {
            Invalidation::None => 0,
            _ => cg.block.invalidation_bytes_nr,
        })
    }

    /// Collect all data blocks referenced by this data group.
    ///
    /// The returned vector contains the `DT` or `DV` blocks in the order they
    /// appear on disk, transparently following any `DL` list chains.
    ///
    /// # Arguments
    /// * `mmap` - Memory mapped file containing the MDF data
    ///
    /// # Returns
    /// A vector of [`DataBlock`] objects or an [`MdfError`] if parsing fails.
    ///
    /// For an MDF 4.2 `##LD` list these are its `##DV` blocks, which hold the
    /// data bytes only: invalidation bytes kept in `##DI` blocks are not part
    /// of them (read the records through `Mdf` / `Channel` instead, which
    /// join both).
    pub fn data_blocks<'a>(
        &self,
        mmap: &'a [u8],
    ) -> Result<Vec<DataBlock<'a>>, MdfError> {
        Ok(self.storage(mmap)?.0)
    }

    /// The data blocks and where the invalidation bytes live.
    pub(crate) fn storage<'a>(
        &self,
        mmap: &'a [u8],
    ) -> Result<(Vec<DataBlock<'a>>, Invalidation<'a>), MdfError> {
        // Unsorted data groups interleave records of several channel groups
        // (each prefixed by a record id). Framing them as fixed-size records
        // of a single group silently mis-decodes the data, so refuse loudly.
        // Metadata access (names, channels) is unaffected — only record/data
        // access goes through here.
        if self.block.record_id_len > 0 && self.channel_groups.len() > 1 {
            return Err(MdfError::BlockSerializationError(
                "unsorted data groups (multiple channel groups per data group) are not supported"
                    .to_string(),
            ));
        }

        let mut collected_blocks = Vec::new();
        let mut invalidation = Invalidation::Inline;

        // Start at the group’s primary data pointer
        let mut current_block_address = self.block.data_block_addr;
        let mut visited = std::collections::HashSet::new();
        while current_block_address != 0 {
            if !visited.insert(current_block_address) {
                return Err(MdfError::BlockLinkError(format!(
                    "cycle detected in data block chain at address {:#x}",
                    current_block_address
                )));
            }
            let byte_offset = current_block_address as usize;

            // Read the block header (bounds-checked)
            let header_bytes = mmap
                .get(byte_offset..byte_offset.saturating_add(24))
                .ok_or(MdfError::TooShortBuffer {
                    actual:   mmap.len(),
                    expected: byte_offset.saturating_add(24),
                    file:     file!(),
                    line:     line!(),
                })?;
            let block_header = BlockHeader::from_bytes(header_bytes)?;
            // An ##LD chain continues with ##LD blocks only: a ##DT/##DL here
            // would be framed without its inline invalidation bytes.
            if !matches!(invalidation, Invalidation::Inline) && block_header.id != "##LD" {
                return Err(MdfError::BlockSerializationError(format!(
                    "##LD chained to a {} block",
                    block_header.id
                )));
            }

            match block_header.id.as_str() {
                "##DT" | "##DV" => {
                    // Single contiguous DataBlock
                    let data_block = DataBlock::from_bytes(&mmap[byte_offset..])?;
                    collected_blocks.push(data_block);
                    // No list to follow, we’re done
                    current_block_address = 0;
                }
                "##LD" => {
                    let list = ListDataBlock::from_bytes(&mmap[byte_offset..])?;
                    // ##DV blocks hold no record id (MDF 4.2).
                    if self.block.record_id_len != 0 {
                        return Err(MdfError::BlockSerializationError(
                            "##LD data in a data group with record ids is not supported".to_string(),
                        ));
                    }
                    if current_block_address != self.block.data_block_addr
                        && matches!(invalidation, Invalidation::Inline)
                    {
                        return Err(MdfError::BlockSerializationError(
                            "##LD chained after another data block type".to_string(),
                        ));
                    }
                    let mut di = match std::mem::replace(&mut invalidation, Invalidation::None) {
                        Invalidation::Separate(di) => Some(di),
                        _ => None,
                    };
                    if list.has_invalidation() && di.is_none() && !collected_blocks.is_empty() {
                        return Err(MdfError::BlockSerializationError(
                            "##LD chain mixes lists with and without ##DI blocks".to_string(),
                        ));
                    }
                    if list.has_invalidation() {
                        let di = di.get_or_insert_with(Vec::new);
                        for &addr in &list.invalidation_links {
                            if addr == 0 {
                                return Err(MdfError::BlockSerializationError(
                                    "##LD with a NIL ##DI link (all values of one block valid) \
                                     is not supported"
                                        .to_string(),
                                ));
                            }
                            let block = DataBlock::from_bytes(block_from(mmap, addr)?)?;
                            if block.header.id != "##DI" {
                                return Err(MdfError::BlockIDError {
                                    actual: block.header.id.clone(),
                                    expected: "##DI".to_string(),
                                });
                            }
                            di.push(block);
                        }
                    } else {
                        // Like the index and the converter: only lists that
                        // follow data blocks must agree on ##DI.
                        if di.is_some() && !collected_blocks.is_empty() {
                            return Err(MdfError::BlockSerializationError(
                                "##LD chain mixes lists with and without ##DI blocks".to_string(),
                            ));
                        }
                        di = None;
                    }
                    for &addr in &list.data_links {
                        // A NIL data link would shift every later ##DV record
                        // against its ##DI bytes.
                        if addr == 0 {
                            return Err(MdfError::BlockSerializationError(
                                "##LD with a NIL data block link is not supported".to_string(),
                            ));
                        }
                        let block = DataBlock::from_bytes(block_from(mmap, addr)?)?;
                        if block.header.id != "##DV" {
                            return Err(MdfError::BlockIDError {
                                actual: block.header.id.clone(),
                                expected: "##DV".to_string(),
                            });
                        }
                        collected_blocks.push(block);
                    }
                    invalidation = match di {
                        Some(di) => Invalidation::Separate(di),
                        None => Invalidation::None,
                    };
                    current_block_address = list.next;
                }
                "##DL" => {
                    // Fragmented list of data blocks
                    let data_list_block = DataListBlock::from_bytes(&mmap[byte_offset..])?;

                    // Parse each fragment in this list
                    for &fragment_address in &data_list_block.data_links {
                        if fragment_address == 0 {
                            continue; // null link
                        }
                        let fragment_offset = fragment_address as usize;
                        let fragment_bytes =
                            mmap.get(fragment_offset..).ok_or(MdfError::TooShortBuffer {
                                actual:   mmap.len(),
                                expected: fragment_offset.saturating_add(24),
                                file:     file!(),
                                line:     line!(),
                            })?;
                        let fragment_block = DataBlock::from_bytes(fragment_bytes)?;
                        // ##DI blocks belong in ##LD lists only.
                        if fragment_block.header.id == "##DI" {
                            return Err(MdfError::BlockIDError {
                                actual: fragment_block.header.id.clone(),
                                expected: "##DT / ##DV".to_string(),
                            });
                        }

                        collected_blocks.push(fragment_block);
                    }

                    // Move to the next DLBLOCK in the chain (0 = end)
                    current_block_address = data_list_block.next;
                }

                unexpected_id => {
                    return Err(MdfError::BlockIDError {
                        actual: unexpected_id.to_string(),
                        expected: "##DT / ##DV / ##DL / ##LD".to_string(),
                    });
                }
            }
        }

        Ok((collected_blocks, invalidation))
    }
}

/// The file bytes from `addr` on (at least a block header).
fn block_from(mmap: &[u8], addr: u64) -> Result<&[u8], MdfError> {
    usize::try_from(addr).ok().and_then(|a| mmap.get(a..)).filter(|b| b.len() >= 24).ok_or(
        MdfError::TooShortBuffer {
            actual: mmap.len(),
            expected: (addr as usize).saturating_add(24),
            file: file!(),
            line: line!(),
        },
    )
}