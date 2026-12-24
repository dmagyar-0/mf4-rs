//! Walk an MDF file's metadata via a [`crate::index::ByteRangeReader`].
//!
//! Mirrors the mmap-based walk in [`crate::parsing::mdf_file::MdfFile::parse_from_file`]
//! but issues range reads instead of slicing into a memory map. Only metadata
//! is read (block headers, channel/group descriptors, name/comment text
//! blocks, conversion blocks). Sample data is not touched. This is the
//! foundation for building an [`crate::index::MdfIndex`] from a remote source
//! such as an HTTP URL or S3 object without downloading the whole file.
//!
//! ## Tolerant walking for gap-discovery probes
//!
//! When the reader is a gap-discovery probe ([`ByteRangeReader::is_probing`]
//! returns `true` — e.g. the wasm `RecordingRangeReader` driving an
//! incremental, range-fetched build), a failed structural read no longer
//! aborts the whole walk. Instead it **skips just the unreadable subtree**
//! (the rest of this channel's fields, this group's remaining channels, or
//! this data group's remaining channel groups) and keeps walking everywhere
//! else the chain is already known. The reader has already recorded the miss
//! before returning the error, so nothing is lost — the next pass, fed the
//! fetched bytes, picks up where this one skipped. This turns "one gap
//! discovered per pass" into "every independent subtree's frontier gap
//! discovered in one pass", so a JS driver batching the reported ranges
//! converges in a handful of round-trips instead of one per metadata block.
//! On-demand readers (the default `is_probing() == false`: local files, plain
//! HTTP, `CachingRangeReader`) are completely unaffected — every read stays
//! fatal, exactly as before this was added.

use crate::blocks::channel_array_block::{self, ChannelArrayBlock, ElementBudget};
use crate::blocks::channel_block::ChannelBlock;
use crate::blocks::channel_group_block::ChannelGroupBlock;
use crate::blocks::common::{BlockHeader, BlockParse, CopyBudget, read_string_block_via_reader};
use crate::blocks::data_group_block::DataGroupBlock;
use crate::blocks::header_block::HeaderBlock;
use crate::blocks::identification_block::IdentificationBlock;
use crate::error::MdfError;
use crate::index::ByteRangeReader;
use std::collections::HashSet;

/// Record `addr` as visited, refusing a linked list that revisits a block
/// (the same rule the in-memory parser applies).
fn check_new(visited: &mut HashSet<u64>, addr: u64, list: &str) -> Result<(), MdfError> {
    if visited.insert(addr) {
        Ok(())
    } else {
        Err(MdfError::BlockLinkError(format!(
            "cycle detected in {list} linked list at address {addr:#x}"
        )))
    }
}

/// The element channels of `cn` when it is an array channel the element
/// mapping describes ([`ChannelArrayBlock::element_channels`]), else `None`.
///
/// Mirrors `mdf_file::array_elements`, so `Mdf` and every index see the same
/// channels: a `##CA` that cannot be used (link outside the file, truncated or
/// malformed block, longer than [`channel_array_block::MAX_BLOCK_LEN`]) leaves
/// the channel unexpanded instead of failing the build. Only a read error
/// other than "outside the data" (I/O, network, a probing miss) is returned.
///
/// A block that does not lie inside `file_size` is never requested: an HTTP
/// source refuses such a range outright, and a probing build would ask for it
/// on every pass without ever converging.
fn read_array_elements<R>(
    reader: &mut R,
    cn: &ChannelBlock,
    name: Option<&str>,
    record_bytes: u32,
    file_size: u64,
    budget: &mut ElementBudget,
) -> Result<Option<Vec<ChannelBlock>>, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let inside = |length: u64| {
        cn.component_addr
            .checked_add(length)
            .is_some_and(|end| end <= file_size)
    };
    if cn.component_addr == 0 || !inside(24) {
        return Ok(None);
    }
    let read = |reader: &mut R, length: u64| match reader.read_range(cn.component_addr, length) {
        Ok(bytes) => Ok(Some(bytes)),
        // Local readers report a range past the end of the data this way.
        Err(MdfError::TooShortBuffer { .. }) => Ok(None),
        Err(e) => Err(e),
    };
    let Some(head) = read(reader, 24)? else { return Ok(None) };
    let Ok(header) = BlockHeader::from_bytes(&head) else {
        return Ok(None);
    };
    if header.id != "##CA" || header.block_len > channel_array_block::MAX_BLOCK_LEN || !inside(header.block_len) {
        return Ok(None);
    }
    let Some(bytes) = read(reader, header.block_len)? else {
        return Ok(None);
    };
    let Ok(ca) = ChannelArrayBlock::from_bytes(&bytes) else {
        return Ok(None);
    };
    Ok(budget.expand(&ca, cn, name.unwrap_or_default(), record_bytes))
}

pub(crate) struct WalkedChannel {
    pub block: ChannelBlock,
    pub name: Option<String>,
    pub unit: Option<String>,
    pub comment: Option<String>,
    /// File offset of the channel's `##CC` conversion block (0 = none).
    ///
    /// The walk deliberately does **not** fetch or resolve the conversion
    /// block: doing so up front would issue a burst of range requests (the
    /// block, its referenced text blocks, and any nested conversions) for
    /// every channel while building the index. Only the address is recorded;
    /// the index resolves it lazily on the first value read.
    pub conversion_addr: u64,
}

pub(crate) struct WalkedGroup {
    /// File offset of the `##CG` block (target of MDF 4.2 remote-master links).
    pub cg_addr: u64,
    pub record_id_len: u8,
    pub data_block_addr: u64,
    pub cg: ChannelGroupBlock,
    pub cg_name: Option<String>,
    pub cg_comment: Option<String>,
    pub channels: Vec<WalkedChannel>,
}

pub(crate) struct ReaderWalkResult {
    #[allow(dead_code)]
    pub identification: IdentificationBlock,
    pub header: HeaderBlock,
    pub groups: Vec<WalkedGroup>,
}

const ID_BLOCK_LEN: u64 = 64;
const HD_BLOCK_LEN: u64 = 104;
const DG_BLOCK_LEN: u64 = 64;
const CG_BLOCK_LEN: u64 = 104;
const CN_BLOCK_LEN: u64 = 160;
/// Most links a `##CN` can have: eight fixed, 65535 attachments, three default-X.
const MAX_CN_LINKS: u64 = 8 + 65_535 + 3;

/// `file_size` bounds the `##CA` reads of array channels (see
/// [`read_array_elements`]).
pub(crate) fn walk<R>(reader: &mut R, file_size: u64) -> Result<ReaderWalkResult, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    // ##ID at offset 0, ##HD at offset 64.
    let id_bytes = reader.read_range(0, ID_BLOCK_LEN)?;
    let identification = IdentificationBlock::from_bytes(&id_bytes)?;

    let hd_bytes = reader.read_range(ID_BLOCK_LEN, HD_BLOCK_LEN)?;
    let header = HeaderBlock::from_bytes(&hd_bytes)?;

    let mut element_budget = ElementBudget::new(file_size);
    let mut text_budget = CopyBudget::new(file_size);
    let mut groups = Vec::new();
    let mut dg_addr = header.first_dg_addr;
    // A chain that links back to an earlier block would otherwise be walked
    // forever (each lap re-reading and re-collecting the same blocks).
    let mut visited_dg = HashSet::new();
    while dg_addr != 0 {
        check_new(&mut visited_dg, dg_addr, "data group")?;
        let dg_bytes = match reader.read_range(dg_addr, DG_BLOCK_LEN) {
            Ok(b) => b,
            Err(e) => {
                // Batched gap discovery (see the module doc comment): the
                // reader already recorded this miss. The ##DG chain cannot be
                // chased any further without these bytes (next_dg_addr lives
                // inside them), but every group discovered so far is kept —
                // this pass' result is partial and callers MUST discard it
                // and retry once the miss has been supplied (enforced by
                // `MdfIndex::from_range_reader`'s callers, which only accept
                // a build once a pass records zero misses).
                if reader.is_probing() {
                    break;
                }
                return Err(e);
            }
        };
        let dg = DataGroupBlock::from_bytes(&dg_bytes)?;
        let next_dg_addr = dg.next_dg_addr;
        let mut cg_addr = dg.first_cg_addr;
        let mut cg_count = 0usize;
        let mut visited_cg = HashSet::new();

        while cg_addr != 0 {
            check_new(&mut visited_cg, cg_addr, "channel group")?;
            cg_count += 1;
            let cg_bytes = match reader.read_range(cg_addr, CG_BLOCK_LEN) {
                Ok(b) => b,
                Err(e) => {
                    // Same batched gap discovery rationale as the ##DG read
                    // above: stop walking this data group's channel-group
                    // chain, but `next_dg_addr` is already known (read above),
                    // so move on to the next data group instead of aborting
                    // the whole walk.
                    if reader.is_probing() {
                        break;
                    }
                    return Err(e);
                }
            };
            // An MDF 4.2 `##CG` carrying `cg_cg_master` has a 7th link and is
            // 112 bytes long; fetch the rest of it when the header says so
            // (links + 32-byte data section, bounded against corrupt counts).
            let header = ChannelGroupBlock::parse_header(&cg_bytes)?;
            let cg_bytes = if header.block_len > CG_BLOCK_LEN && header.links_nr > 6 {
                let len = header.links_nr.min(64) * 8 + 24 + 32;
                match reader.read_range(cg_addr, header.block_len.min(len)) {
                    Ok(b) => b,
                    // A probing miss, handled like the first ##CG read.
                    Err(_) if reader.is_probing() => break,
                    Err(e) => return Err(e),
                }
            } else {
                cg_bytes
            };
            let cg = ChannelGroupBlock::from_bytes(&cg_bytes)?;
            let next_cg_addr = cg.next_cg_addr;

            let cg_name = read_string_block_via_reader(reader, cg.acq_name_addr)?;
            let cg_comment = read_string_block_via_reader(reader, cg.comment_addr)?;

            element_budget.start_group(cg.samples_byte_nr);
            let mut channels = Vec::new();
            let mut ch_addr = cg.first_ch_addr;
            let mut visited_cn = HashSet::new();
            while ch_addr != 0 {
                check_new(&mut visited_cn, ch_addr, "channel")?;
                let cn_bytes = match reader.read_range(ch_addr, CN_BLOCK_LEN) {
                    Ok(b) => b,
                    Err(e) => {
                        // Same batched gap discovery rationale again: stop
                        // walking this group's channel chain (keeping the
                        // channels already found), and continue with the
                        // group and the next channel group — `next_cg_addr`
                        // is already known.
                        if reader.is_probing() {
                            break;
                        }
                        return Err(e);
                    }
                };
                // A ##CN with attachment (or default-X) links is longer than
                // 160 bytes and its data section moves back: fetch all of it.
                let cn_header = ChannelBlock::parse_header(&cn_bytes)?;
                let cn_bytes = if cn_header.links_nr > 8 {
                    let len = cn_header.links_nr.min(MAX_CN_LINKS) * 8 + 24 + 72;
                    if ch_addr.checked_add(len).is_none_or(|end| end > file_size) {
                        return Err(MdfError::BlockSerializationError(format!(
                            "##CN block at {ch_addr:#x} reaches past the end of the file"
                        )));
                    }
                    match reader.read_range(ch_addr, len) {
                        Ok(b) => b,
                        // A probing miss, handled like the first ##CN read.
                        Err(_) if reader.is_probing() => break,
                        Err(e) => return Err(e),
                    }
                } else {
                    cn_bytes
                };
                let cn = ChannelBlock::from_bytes(&cn_bytes)?;
                let next_ch_addr = cn.next_ch_addr;

                let name = read_string_block_via_reader(reader, cn.name_addr)?;
                let unit = read_string_block_via_reader(reader, cn.unit_addr)?;
                let comment = read_string_block_via_reader(reader, cn.comment_addr)?;
                text_budget.texts([&name, &unit, &comment])?;

                // Record where the conversion lives, but do not fetch/resolve
                // it now — that happens lazily on the first value read.
                let conversion_addr = cn.conversion_addr;

                // An array channel becomes one scalar channel per element.
                let elements = match read_array_elements(
                    reader,
                    &cn,
                    name.as_deref(),
                    cg.samples_byte_nr,
                    file_size,
                    &mut element_budget,
                ) {
                    Ok(elements) => elements,
                    // A probing miss: the reader recorded it, the next pass
                    // (fed the fetched bytes) expands the array.
                    Err(_) if reader.is_probing() => None,
                    Err(e) => return Err(e),
                };
                match elements {
                    Some(elements) => {
                        for element in elements {
                            text_budget.texts([&element.name, &unit, &comment])?;
                            channels.push(WalkedChannel {
                                name: element.name.clone(),
                                block: element,
                                unit: unit.clone(),
                                comment: comment.clone(),
                                conversion_addr,
                            });
                        }
                    }
                    None => channels.push(WalkedChannel {
                        block: cn,
                        name,
                        unit,
                        comment,
                        conversion_addr,
                    }),
                }

                ch_addr = next_ch_addr;
            }

            groups.push(WalkedGroup {
                cg_addr,
                record_id_len: dg.record_id_len,
                data_block_addr: dg.data_block_addr,
                cg,
                cg_name,
                cg_comment,
                channels,
            });

            cg_addr = next_cg_addr;
        }

        // Unsorted data groups (a record-ID prefix with several channel
        // groups sharing the same data blocks) cannot be represented by the
        // index: every CG would be indexed against the same interleaved
        // records. Reject them with a clear error instead.
        if dg.record_id_len > 0 && cg_count > 1 {
            return Err(MdfError::BlockSerializationError(
                "unsorted data groups (record IDs with multiple channel groups) \
                 are not supported by the index"
                    .to_string(),
            ));
        }

        dg_addr = next_dg_addr;
    }

    Ok(ReaderWalkResult {
        identification,
        header,
        groups,
    })
}
