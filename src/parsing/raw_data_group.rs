use crate::blocks::{
    common::{BlockHeader, BlockParse, bytes_from, check_stored_lengths},
    data_block::DataBlock,
    data_group_block::DataGroupBlock,
    data_list_block::DataListBlock,
    dz_block::HeaderListBlock,
    list_data_block::ListDataBlock,
};
use crate::error::MdfError;
use crate::parsing::raw_channel_group::RawChannelGroup;
use crate::parsing::record_stream::{RecordSections, Section};

/// Where a data group keeps the invalidation bytes of its records.
pub(crate) enum Invalidation<'a> {
    /// At the end of every record (`##DT` / `##DL`), as `cg_inval_bytes`
    /// says.
    Inline,
    /// MDF 4.2 `##LD` with `##DI` blocks: apart from the data bytes, one
    /// `cg_inval_bytes` run per record across these blocks.
    Separate(Vec<Section<'a>>),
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
        let data_size = (self.block.record_id_len as usize).saturating_add(cg.block.samples_byte_nr as usize);
        let inval = cg.block.invalidation_bytes_nr as usize;
        Ok(match invalidation {
            Invalidation::Inline => RecordSections::new(blocks, data_size.saturating_add(inval)),
            Invalidation::None => RecordSections::new(blocks, data_size),
            Invalidation::Separate(di) => {
                if data_size == 0 {
                    return Err(MdfError::Unsupported(
                        "##LD with ##DI blocks but no data bytes per record is not supported".to_string(),
                    ));
                }
                // ##DI block i holds the invalidation bytes of ##DV block i.
                let (data_size, inval_size) = (data_size as u64, inval.max(1) as u64);
                let paired = blocks.len() == di.len()
                    && blocks.iter().zip(&di).all(|(v, i)| {
                        v.len() / data_size == i.len() / inval_size
                            && v.len() % data_size == 0
                            && i.len() % inval_size == 0
                    });
                if !paired {
                    return Err(MdfError::InvalidFile(
                        "##LD ##DV and ##DI blocks do not hold the same records".to_string(),
                    ));
                }
                RecordSections::new(blocks, data_size as usize).with_invalidation(RecordSections::new(di, inval))
            }
        })
    }

    /// Number of records of `cg`, and whether stored data confirms it: the
    /// whole records in the data blocks, whatever the group's cycle count
    /// says (0 in a file that was never finalized). A group that stores no
    /// bytes per record (only virtual or zero-width channels) has only its cycle count; it
    /// is limited to the most records of any of `file_groups` that uses it as
    /// its master and does store data. `MdfIndex::records` is the same rule.
    pub(crate) fn records(
        &self,
        cg: &RawChannelGroup,
        file_groups: &[RawDataGroup],
        mmap: &[u8],
    ) -> Result<(u64, bool), MdfError> {
        if self.stores_records(cg, mmap)? {
            let sections = self.record_sections(cg, mmap)?;
            let records = sections.record_count();
            return Ok((records, sections.confirms(records)));
        }
        let users = file_groups
            .iter()
            .flat_map(|dg| dg.channel_groups.iter().map(move |g| (dg, g)))
            .filter(|(dg, g)| {
                g.block.master_cg_addr == cg.addr
                    && cg.addr != 0
                    && g.block.samples_byte_nr > 0
                    && dg.block.data_block_addr != 0
            })
            .filter_map(|(dg, g)| dg.record_sections(g, mmap).ok());
        let cycles = cg.block.cycles_nr;
        let mut most: Option<RecordSections> = None;
        for sections in users {
            if most.as_ref().is_none_or(|m| sections.record_count() > m.record_count()) {
                most = Some(sections);
            }
            if most.as_ref().is_some_and(|m| m.record_count() >= cycles) {
                break; // As in any sound file with its first user.
            }
        }
        Ok(match most {
            Some(sections) => {
                let records = cycles.min(sections.record_count());
                (records, sections.confirms(records))
            }
            None => (cycles, false),
        })
    }

    /// Whether the records of `cg` have any bytes.
    pub(crate) fn stores_records(&self, cg: &RawChannelGroup, mmap: &[u8]) -> Result<bool, MdfError> {
        Ok(self.block.record_id_len > 0
            || cg.block.samples_byte_nr > 0
            || self.stored_invalidation_bytes(cg, mmap)? > 0)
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
    ///
    /// The blocks are slices of the file, so compressed (`##DZ`) data cannot
    /// be returned: it is an error here (`Mdf` / `Channel` inflate it).
    pub fn data_blocks<'a>(&self, mmap: &'a [u8]) -> Result<Vec<DataBlock<'a>>, MdfError> {
        self.storage(mmap)?
            .0
            .iter()
            .map(|section| {
                section.as_block().cloned().ok_or_else(|| {
                    MdfError::Unsupported(
                        "the data group is compressed (##DZ blocks), which data_blocks() cannot \
                         return as slices of the file — read it through Mdf / Channel"
                            .to_string(),
                    )
                })
            })
            .collect()
    }

    /// The data blocks and where the invalidation bytes live.
    ///
    /// Compressed `##DZ` blocks (reached directly or through a `##HL` list)
    /// stand in for the block they replace; they are inflated on first use.
    pub(crate) fn storage<'a>(&self, mmap: &'a [u8]) -> Result<(Vec<Section<'a>>, Invalidation<'a>), MdfError> {
        // Unsorted data groups interleave records of several channel groups
        // (each prefixed by a record id). Framing them as fixed-size records
        // of a single group silently mis-decodes the data, so refuse loudly.
        // Metadata access (names, channels) is unaffected — only record/data
        // access goes through here.
        if self.block.record_id_len > 0 && self.channel_groups.len() > 1 {
            return Err(MdfError::Unsupported(
                "unsorted data groups (multiple channel groups per data group) are not supported".to_string(),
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
            let block = bytes_from(mmap, current_block_address, 24)?;
            let block_header = BlockHeader::from_bytes(block)?;
            // An ##LD chain continues with ##LD blocks only: a ##DT/##DL here
            // would be framed without its inline invalidation bytes.
            if !matches!(invalidation, Invalidation::Inline) && block_header.id != "##LD" {
                return Err(MdfError::InvalidFile(format!(
                    "##LD chained to a {} block",
                    block_header.id
                )));
            }

            match block_header.id.as_str() {
                "##DT" | "##DV" | "##DZ" => {
                    // Single contiguous data block
                    collected_blocks.push(Section::at(mmap, current_block_address, &["##DT", "##DV"])?);
                    // No list to follow, we’re done
                    current_block_address = 0;
                }
                "##LD" => {
                    let list = ListDataBlock::from_bytes(block)?;
                    // ##DV blocks hold no record id (MDF 4.2).
                    if self.block.record_id_len != 0 {
                        return Err(MdfError::Unsupported(
                            "##LD data in a data group with record ids is not supported".to_string(),
                        ));
                    }
                    if current_block_address != self.block.data_block_addr
                        && matches!(invalidation, Invalidation::Inline)
                    {
                        return Err(MdfError::InvalidFile(
                            "##LD chained after another data block type".to_string(),
                        ));
                    }
                    let mut di = match std::mem::replace(&mut invalidation, Invalidation::None) {
                        Invalidation::Separate(di) => Some(di),
                        _ => None,
                    };
                    if list.has_invalidation() && di.is_none() && !collected_blocks.is_empty() {
                        return Err(MdfError::InvalidFile(
                            "##LD chain mixes lists with and without ##DI blocks".to_string(),
                        ));
                    }
                    if list.has_invalidation() {
                        let di = di.get_or_insert_with(Vec::new);
                        for &addr in &list.invalidation_links {
                            if addr == 0 {
                                return Err(MdfError::Unsupported(
                                    "##LD with a NIL ##DI link (all values of one block valid) \
                                     is not supported"
                                        .to_string(),
                                ));
                            }
                            di.push(Section::at(mmap, addr, &["##DI"])?);
                        }
                    } else {
                        // Like the index and the converter: only lists that
                        // follow data blocks must agree on ##DI.
                        if di.is_some() && !collected_blocks.is_empty() {
                            return Err(MdfError::InvalidFile(
                                "##LD chain mixes lists with and without ##DI blocks".to_string(),
                            ));
                        }
                        di = None;
                    }
                    for &addr in &list.data_links {
                        // A NIL data link would shift every later ##DV record
                        // against its ##DI bytes.
                        if addr == 0 {
                            return Err(MdfError::Unsupported(
                                "##LD with a NIL data block link is not supported".to_string(),
                            ));
                        }
                        collected_blocks.push(Section::at(mmap, addr, &["##DV"])?);
                    }
                    invalidation = match di {
                        Some(di) => Invalidation::Separate(di),
                        None => Invalidation::None,
                    };
                    current_block_address = list.next;
                }
                "##DL" => {
                    // Fragmented list of data blocks
                    let data_list_block = DataListBlock::from_bytes(block)?;

                    // Parse each fragment in this list
                    for &fragment_address in &data_list_block.data_links {
                        if fragment_address == 0 {
                            continue; // null link
                        }
                        // ##DI blocks belong in ##LD lists only.
                        collected_blocks.push(Section::at(mmap, fragment_address, &["##DT", "##DV"])?);
                    }

                    // Move to the next DLBLOCK in the chain (0 = end)
                    current_block_address = data_list_block.next;
                }

                "##HL" => {
                    // Header of a list of compressed blocks: continue with
                    // its first ##DL.
                    let hl = HeaderListBlock::from_bytes(block)?;
                    current_block_address = hl.first_dl;
                }

                unexpected_id => {
                    return Err(MdfError::BlockIDError {
                        actual: unexpected_id.to_string(),
                        expected: "##DT / ##DV / ##DZ / ##DL / ##HL / ##LD".to_string(),
                    });
                }
            }
        }

        let bits = match &invalidation {
            Invalidation::Separate(di) => di.as_slice(),
            _ => &[],
        };
        let stored = collected_blocks.iter().chain(bits).map(Section::stored_len);
        check_stored_lengths(stored, mmap.len() as u64)?;
        Ok((collected_blocks, invalidation))
    }
}
