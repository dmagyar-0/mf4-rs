//! Walk an MDF file's metadata via a [`crate::io::ByteRangeReader`].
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

use crate::blocks::channel_array_block::{self, ChannelArrayBlock};
use crate::blocks::channel_block::{CC_UNIT_END, ChannelBlock, conversion_unit_link, lenient_unit};
use crate::blocks::channel_group_block::ChannelGroupBlock;
use crate::blocks::common::{BlockHeader, BlockParse, read_string_block_via_reader};
use crate::blocks::data_group_block::DataGroupBlock;
use crate::blocks::header_block::HeaderBlock;
use crate::blocks::identification_block::IdentificationBlock;
use crate::blocks::limits::{CopyBudget, WalkLimits};
use crate::error::MdfError;
use crate::io::{ByteRangeReader, is_gap};

/// [`ChannelBlock::unit_address`] through a reader. 0 also in a probing pass
/// that does not have the conversion yet.
fn unit_address<R>(reader: &mut R, cn: &ChannelBlock, file_size: u64) -> Result<u64, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let end = cn.conversion_addr.checked_add(CC_UNIT_END);
    if cn.unit_addr != 0 || cn.conversion_addr == 0 || end.is_none_or(|end| end > file_size) {
        return Ok(cn.unit_addr);
    }
    let block = reader.read_range_optional(cn.conversion_addr, CC_UNIT_END)?;
    Ok(block.map_or(0, |block| conversion_unit_link(&block)))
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
    limits: &mut WalkLimits,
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
    Ok(limits.elements.expand(&ca, cn, name.unwrap_or_default(), record_bytes))
}

pub(crate) struct WalkedChannel {
    pub block: ChannelBlock,
    pub name: Option<String>,
    pub unit: Option<String>,
    pub comment: Option<String>,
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
    /// What the walk left of the memory for metadata.
    pub memory: CopyBudget,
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

    let mut limits = WalkLimits::new(file_size);
    let mut groups = Vec::new();
    let mut dg_addr = header.first_dg_addr;
    // A chain that links back to an earlier block would otherwise be walked
    // forever (each lap re-reading and re-collecting the same blocks).
    let dg_list = limits.start_list();
    while dg_addr != 0 {
        limits.visit(dg_list, dg_addr, "data group")?;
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
                if is_gap(reader, &e) {
                    break;
                }
                return Err(e);
            }
        };
        let dg = DataGroupBlock::from_bytes(&dg_bytes)?;
        let next_dg_addr = dg.next_dg_addr;
        let mut cg_addr = dg.first_cg_addr;
        let mut cg_count = 0usize;
        let cg_list = limits.start_list();

        while cg_addr != 0 {
            limits.visit(cg_list, cg_addr, "channel group")?;
            cg_count += 1;
            let cg_bytes = match reader.read_range(cg_addr, CG_BLOCK_LEN) {
                Ok(b) => b,
                Err(e) => {
                    // Same batched gap discovery rationale as the ##DG read
                    // above: stop walking this data group's channel-group
                    // chain, but `next_dg_addr` is already known (read above),
                    // so move on to the next data group instead of aborting
                    // the whole walk.
                    if is_gap(reader, &e) {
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
                    Err(e) if is_gap(reader, &e) => break,
                    Err(e) => return Err(e),
                }
            } else {
                cg_bytes
            };
            let cg = ChannelGroupBlock::from_bytes(&cg_bytes)?;
            let next_cg_addr = cg.next_cg_addr;

            let cg_name = read_string_block_via_reader(reader, cg.acq_name_addr)?;
            let cg_comment = read_string_block_via_reader(reader, cg.comment_addr)?;

            limits.memory.texts([&cg_name, &cg_comment])?;
            limits.elements.start_group(cg.samples_byte_nr);
            let mut channels = Vec::new();
            let mut ch_addr = cg.first_ch_addr;
            let cn_list = limits.start_list();
            while ch_addr != 0 {
                limits.visit(cn_list, ch_addr, "channel")?;
                let cn_bytes = match reader.read_range(ch_addr, CN_BLOCK_LEN) {
                    Ok(b) => b,
                    Err(e) => {
                        // Same batched gap discovery rationale again: stop
                        // walking this group's channel chain (keeping the
                        // channels already found), and continue with the
                        // group and the next channel group — `next_cg_addr`
                        // is already known.
                        if is_gap(reader, &e) {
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
                        return Err(MdfError::InvalidFile(format!(
                            "##CN block at {ch_addr:#x} reaches past the end of the file"
                        )));
                    }
                    match reader.read_range(ch_addr, len) {
                        Ok(b) => b,
                        // A probing miss, handled like the first ##CN read.
                        Err(e) if is_gap(reader, &e) => break,
                        Err(e) => return Err(e),
                    }
                } else {
                    cn_bytes
                };
                let cn = ChannelBlock::from_bytes(&cn_bytes)?;
                limits.channel(&cn)?;
                let next_ch_addr = cn.next_ch_addr;

                let name = read_string_block_via_reader(reader, cn.name_addr)?;
                let unit_addr = unit_address(reader, &cn, file_size)?;
                let unit = lenient_unit(&cn, read_string_block_via_reader(reader, unit_addr))?;
                let comment = read_string_block_via_reader(reader, cn.comment_addr)?;
                limits.memory.texts([&name, &unit, &comment])?;

                // An array channel becomes one scalar channel per element.
                let elements =
                    match read_array_elements(reader, &cn, name.as_deref(), cg.samples_byte_nr, file_size, &mut limits)
                    {
                        Ok(elements) => elements,
                        // A probing miss: the reader recorded it, the next pass
                        // (fed the fetched bytes) expands the array.
                        Err(e) if is_gap(reader, &e) => None,
                        Err(e) => return Err(e),
                    };
                match elements {
                    Some(elements) => {
                        for element in elements {
                            limits.memory.texts([&element.name, &unit, &comment])?;
                            channels.push(WalkedChannel {
                                name: element.name.clone(),
                                block: element,
                                unit: unit.clone(),
                                comment: comment.clone(),
                            });
                        }
                    }
                    None => channels.push(WalkedChannel {
                        block: cn,
                        name,
                        unit,
                        comment,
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
            return Err(MdfError::Unsupported(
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
        memory: limits.memory,
    })
}
