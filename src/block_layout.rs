//! Block layout visualization for MDF4 files.
//!
//! Walks every block in a memory-mapped MDF file, records the byte range it
//! occupies and the links it carries, and renders the result as a flat table,
//! an indented tree, or JSON. Useful for inspecting how data is laid out on
//! disk, verifying link chains and comparing structure against the MDF 4.1
//! specification.

use crate::blocks::limits::CopyBudget;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;

use serde::{Deserialize, Serialize};

use crate::blocks::attachment_block::AttachmentBlock;
use crate::blocks::channel_array_block::ChannelArrayBlock;
use crate::blocks::channel_block::ChannelBlock;
use crate::blocks::channel_group_block::ChannelGroupBlock;
use crate::blocks::common::{BlockHeader, BlockParse, bytes_from, read_string_block, slice_at};
use crate::blocks::conversion::ConversionBlock;
use crate::blocks::data_group_block::DataGroupBlock;
use crate::blocks::data_list_block::DataListBlock;
use crate::blocks::dz_block::{DZ_HEADER_LEN, DzInfo, HeaderListBlock};
use crate::blocks::file_history_block::FileHistoryBlock;
use crate::blocks::header_block::HeaderBlock;
use crate::blocks::identification_block::IdentificationBlock;
use crate::blocks::list_data_block::ListDataBlock;
use crate::blocks::metadata_block::MetadataBlock;
use crate::blocks::source_block::SourceBlock;
use crate::blocks::text_block::TextBlock;
use crate::error::MdfError;

/// A named link inside a block.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LinkInfo {
    /// Human-readable name of the link field (e.g. `first_dg_addr`).
    pub name: String,
    /// Absolute file offset the link points to. `0` means null.
    pub target: u64,
    /// Block ID at that offset if it could be resolved (e.g. `##TX`).
    pub target_type: Option<String>,
}

/// A single block visited while walking the file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BlockInfo {
    /// Absolute file offset where the block starts.
    pub offset: u64,
    /// Byte immediately after the block (`offset + size`).
    pub end_offset: u64,
    /// Total size of the block in bytes (`block_len` from its header, or 64
    /// for the identification block).
    pub size: u64,
    /// MDF block ID (`##HD`, `##DG`, …) or `##ID` for the identification
    /// block.
    pub block_type: String,
    /// Short description of the block's role (e.g. `Channel 'Time'`).
    pub description: String,
    /// All links carried by the block, in their on-disk order.
    pub links: Vec<LinkInfo>,
    /// Additional free-form details (e.g. record layout of a `##DT`).
    pub extra: Option<String>,
}

/// A stretch of the file that was not covered by any visited block.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GapInfo {
    /// Offset of its first byte.
    pub start: u64,
    /// Offset after its last byte.
    pub end: u64,
    /// Its length in bytes.
    pub size: u64,
}

/// Full layout of an MDF file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FileLayout {
    /// Size of the file in bytes.
    pub file_size: u64,
    /// Blocks sorted by offset.
    pub blocks: Vec<BlockInfo>,
    /// Byte ranges inside the file that no visited block covered.
    pub gaps: Vec<GapInfo>,
}

impl FileLayout {
    /// Build a layout by reading an MDF file from disk into memory.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_file(path: &str) -> Result<Self, MdfError> {
        let data = fs::read(path).map_err(|e| MdfError::at_path(e, "open", path))?;
        Self::from_bytes(&data)
    }

    /// Build a layout by walking an in-memory MDF image.
    pub fn from_bytes(data: &[u8]) -> Result<Self, MdfError> {
        let mut walker = Walker::new(data);
        walker.walk()?;
        let mut blocks = walker.blocks;
        blocks.sort_by_key(|b| b.offset);
        let gaps = compute_gaps(data.len() as u64, &blocks);
        Ok(FileLayout {
            file_size: data.len() as u64,
            blocks,
            gaps,
        })
    }

    /// Render a flat, sorted listing followed by per-block link sections.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "MDF block layout (file size: {} bytes / 0x{:x})",
            self.file_size, self.file_size
        );
        let _ = writeln!(out);
        let _ = writeln!(out, "Blocks ({} total), sorted by offset:", self.blocks.len());
        let _ = writeln!(
            out,
            "{:<12}  {:<12}  {:>10}  {:<6}  description",
            "offset", "end", "size", "type"
        );
        let _ = writeln!(out, "{:-<12}  {:-<12}  {:->10}  {:-<6}  {:-<60}", "", "", "", "", "");
        for b in &self.blocks {
            let _ = writeln!(
                out,
                "0x{:010x}  0x{:010x}  {:>10}  {:<6}  {}",
                b.offset, b.end_offset, b.size, b.block_type, b.description
            );
            if let Some(extra) = &b.extra {
                let _ = writeln!(out, "{:<44}{}", "", extra);
            }
        }

        if !self.gaps.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "Unreferenced byte ranges (gaps):");
            for g in &self.gaps {
                let _ = writeln!(out, "  0x{:010x} .. 0x{:010x}  ({} bytes)", g.start, g.end, g.size);
            }
        }

        let _ = writeln!(out);
        let _ = writeln!(out, "Block links:");
        for b in &self.blocks {
            if b.links.is_empty() {
                continue;
            }
            let _ = writeln!(out, "  {} @ 0x{:010x} ({})", b.block_type, b.offset, b.description);
            for link in &b.links {
                if link.target == 0 {
                    let _ = writeln!(out, "    {:<28} -> (null)", link.name);
                } else {
                    let type_label = link.target_type.as_deref().unwrap_or("?");
                    let _ = writeln!(out, "    {:<28} -> 0x{:010x} ({})", link.name, link.target, type_label);
                }
            }
        }
        out
    }

    /// Render the link graph as an indented tree starting at `##ID`.
    pub fn to_tree(&self) -> String {
        let by_offset: HashMap<u64, &BlockInfo> = self.blocks.iter().map(|b| (b.offset, b)).collect();
        let mut out = String::new();
        let mut visited = HashSet::new();
        if let Some(root) = by_offset.get(&0) {
            render_tree_node(root, &by_offset, &mut visited, &mut out, "", true, true, None);
        }
        // Any block unreachable from ##ID (shouldn't normally happen) gets
        // appended as extra roots so nothing is silently dropped.
        for b in &self.blocks {
            if !visited.contains(&b.offset) {
                render_tree_node(b, &by_offset, &mut visited, &mut out, "", true, true, None);
            }
        }
        out
    }

    /// Serialize the layout to a pretty JSON string.
    pub fn to_json(&self) -> Result<String, MdfError> {
        serde_json::to_string_pretty(self).map_err(MdfError::Json)
    }

    /// Write the text listing to `path`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn write_text_to_file(&self, path: &str) -> Result<(), MdfError> {
        fs::write(path, self.to_text())?;
        Ok(())
    }

    /// Write the tree view to `path`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn write_tree_to_file(&self, path: &str) -> Result<(), MdfError> {
        fs::write(path, self.to_tree())?;
        Ok(())
    }

    /// Write JSON to `path`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn write_json_to_file(&self, path: &str) -> Result<(), MdfError> {
        fs::write(path, self.to_json()?)?;
        Ok(())
    }
}

fn compute_gaps(file_size: u64, blocks: &[BlockInfo]) -> Vec<GapInfo> {
    let mut gaps = Vec::new();
    let mut cursor = 0u64;
    for b in blocks {
        if b.offset > cursor {
            gaps.push(GapInfo {
                start: cursor,
                end: b.offset,
                size: b.offset - cursor,
            });
        }
        if b.end_offset > cursor {
            cursor = b.end_offset;
        }
    }
    if cursor < file_size {
        gaps.push(GapInfo {
            start: cursor,
            end: file_size,
            size: file_size - cursor,
        });
    }
    gaps
}

fn render_tree_node(
    node: &BlockInfo,
    by_offset: &HashMap<u64, &BlockInfo>,
    visited: &mut HashSet<u64>,
    out: &mut String,
    prefix: &str,
    is_last: bool,
    is_root: bool,
    link_label: Option<&str>,
) {
    let connector = if is_root {
        ""
    } else if is_last {
        "`-- "
    } else {
        "|-- "
    };
    let label = match link_label {
        Some(l) => format!("({}) ", l),
        None => String::new(),
    };
    let already = visited.contains(&node.offset);
    let _ = writeln!(
        out,
        "{}{}{}{} @ 0x{:010x} [{}]{}",
        prefix,
        connector,
        label,
        node.block_type,
        node.offset,
        node.description,
        if already { " (already listed)" } else { "" }
    );
    if already {
        return;
    }
    visited.insert(node.offset);

    let child_prefix = if is_root {
        String::new()
    } else if is_last {
        format!("{}    ", prefix)
    } else {
        format!("{}|   ", prefix)
    };

    // Resolve children: keep only links that point at a block we actually
    // visited (so we render in the original link order).
    let children: Vec<(usize, &LinkInfo)> = node
        .links
        .iter()
        .enumerate()
        .filter(|(_, l)| l.target != 0 && by_offset.contains_key(&l.target))
        .collect();
    let count = children.len();
    for (idx, (_, link)) in children.into_iter().enumerate() {
        let child = by_offset[&link.target];
        let last_child = idx + 1 == count;
        render_tree_node(
            child,
            by_offset,
            visited,
            out,
            &child_prefix,
            last_child,
            false,
            Some(link.name.as_str()),
        );
    }
}

// ---------------------------------------------------------------------------
// Walker implementation
// ---------------------------------------------------------------------------

/// Deepest nesting of blocks the layout walk follows (conversions referring
/// to conversions, lists inside lists).
const MAX_NESTING: usize = 64;

struct Walker<'a> {
    data: &'a [u8],
    visited: HashSet<u64>,
    names: CopyBudget,
    blocks: Vec<BlockInfo>,
    dg_counter: usize,
    cg_counter: usize,
    cn_counter: usize,
    at_counter: usize,
    nesting: usize,
}

impl<'a> Walker<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            visited: HashSet::new(),
            names: CopyBudget::new(data.len() as u64),
            blocks: Vec::new(),
            dg_counter: 0,
            cg_counter: 0,
            cn_counter: 0,
            at_counter: 0,
            nesting: 0,
        }
    }

    /// The file bytes from `offset` on: at least `needed` of them.
    fn bytes_at(&self, offset: u64, needed: u64) -> Result<&'a [u8], MdfError> {
        bytes_from(self.data, offset, needed)
    }

    /// Run `f` (which may recurse) one level deeper, or skip it past
    /// [`MAX_NESTING`]: a forged chain of nested blocks must not overflow the
    /// stack. The blocks skipped show up as a gap.
    fn nested(&mut self, f: impl FnOnce(&mut Self) -> Result<(), MdfError>) -> Result<(), MdfError> {
        if self.nesting >= MAX_NESTING {
            return Ok(());
        }
        self.nesting += 1;
        let result = f(self);
        self.nesting -= 1;
        result
    }

    fn walk(&mut self) -> Result<(), MdfError> {
        // ##ID (not a standard block header - exactly 64 bytes at offset 0).
        let id = IdentificationBlock::from_bytes(self.bytes_at(0, 64)?)?;
        self.blocks.push(BlockInfo {
            offset: 0,
            end_offset: 64,
            size: 64,
            block_type: "##ID".to_string(),
            description: format!(
                "Identification: version='{}', program='{}'",
                id.version_identifier.trim(),
                id.program_identifier.trim_end()
            ),
            links: Vec::new(),
            extra: Some(format!(
                "version_number={}, standard_unfinalized_flags=0x{:04x}, custom_unfinalized_flags=0x{:04x}",
                id.version_number, id.standard_unfinalized_flags, id.custom_unfinalized_flags
            )),
        });
        self.visited.insert(0);

        self.walk_header(64)?;
        Ok(())
    }

    fn peek_id(&self, offset: u64) -> Option<String> {
        if offset == 0 {
            return None;
        }
        let bytes = slice_at(self.data, offset, 4).ok()?;
        Some(String::from_utf8_lossy(bytes).to_string())
    }

    fn walk_header(&mut self, offset: u64) -> Result<(), MdfError> {
        if !self.visited.insert(offset) {
            return Ok(());
        }
        let hd = HeaderBlock::from_bytes(self.bytes_at(offset, 104)?)?;

        let links = vec![
            self.make_link("first_dg_addr", hd.first_dg_addr),
            self.make_link("file_history_addr", hd.file_history_addr),
            self.make_link("channel_tree_addr", hd.channel_tree_addr),
            self.make_link("first_attachment_addr", hd.first_attachment_addr),
            self.make_link("first_event_addr", hd.first_event_addr),
            self.make_link("comment_addr", hd.comment_addr),
        ];
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(104),
            size: 104,
            block_type: "##HD".to_string(),
            description: format!("Header Block (abs_time={} ns, tz={} min)", hd.abs_time, hd.tz_offset),
            links,
            extra: Some(format!(
                "flags=0x{:02x}, time_flags=0x{:02x}, time_quality=0x{:02x}",
                hd.flags, hd.time_flags, hd.time_quality
            )),
        });

        // Comment and history before data groups, so blocks appear in file order.
        self.walk_text_like(hd.comment_addr)?;
        // A broken history entry ends the chain instead of failing the layout.
        let mut fh_addr = hd.file_history_addr;
        while fh_addr != 0 {
            fh_addr = self.walk_file_history(fh_addr).unwrap_or(0);
        }

        let mut dg_addr = hd.first_dg_addr;
        while dg_addr != 0 {
            let next = self.walk_data_group(dg_addr)?;
            dg_addr = next;
        }

        // A broken attachment ends the chain instead of failing the layout:
        // the layout is the tool for looking at exactly such files.
        let mut at_addr = hd.first_attachment_addr;
        while at_addr != 0 {
            at_addr = self.walk_attachment(at_addr).unwrap_or(0);
        }
        Ok(())
    }

    fn walk_file_history(&mut self, offset: u64) -> Result<u64, MdfError> {
        // Parse before marking the address visited: a history link that points
        // at another block (e.g. a ##DG) must not hide that block from its own
        // walk.
        if self.visited.contains(&offset) {
            return Ok(0);
        }
        let fh = FileHistoryBlock::from_bytes(self.bytes_at(offset, 56)?)?;
        let size = fh.header.block_len;
        if size < 56 {
            return Err(MdfError::BlockLinkError(format!("##FH block_len {size} < 56")));
        }
        self.bytes_at(offset, size)?;
        self.visited.insert(offset);
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##FH".to_string(),
            description: format!("File History (time={} ns)", fh.time_ns),
            links: vec![
                self.make_link("next_fh_addr", fh.next_fh_addr),
                self.make_link("comment_addr", fh.comment_addr),
            ],
            extra: Some(format!(
                "tz={} min, dst={} min, time_flags=0x{:02x}",
                fh.tz_offset_min, fh.dst_offset_min, fh.time_flags
            )),
        });
        self.walk_text_like(fh.comment_addr)?;
        Ok(fh.next_fh_addr)
    }

    fn walk_attachment(&mut self, offset: u64) -> Result<u64, MdfError> {
        if !self.visited.insert(offset) {
            return Ok(0);
        }
        let at = AttachmentBlock::from_bytes(self.bytes_at(offset, 24)?)?;
        let size = at.header.block_len;
        self.bytes_at(offset, size)?;
        let links = vec![
            self.make_link("next_at_addr", at.next_at_addr),
            self.make_link("file_name_addr", at.file_name_addr),
            self.make_link("mime_type_addr", at.mime_type_addr),
            self.make_link("comment_addr", at.comment_addr),
        ];
        let name = read_text_at(self.data, at.file_name_addr).unwrap_or_default();
        let index = self.at_counter;
        self.at_counter += 1;
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##AT".to_string(),
            description: format!(
                "Attachment #{} '{}' ({}{}, {} bytes)",
                index,
                name,
                if at.is_embedded() { "embedded" } else { "external" },
                if at.is_compressed() { ", compressed" } else { "" },
                at.original_size
            ),
            links,
            extra: Some(format!("flags=0x{:04x}, embedded_size={}", at.flags, at.embedded_size)),
        });
        self.walk_text_like(at.file_name_addr)?;
        self.walk_text_like(at.mime_type_addr)?;
        self.walk_text_like(at.comment_addr)?;
        Ok(at.next_at_addr)
    }

    fn walk_data_group(&mut self, offset: u64) -> Result<u64, MdfError> {
        if !self.visited.insert(offset) {
            return Ok(0);
        }
        let dg = DataGroupBlock::from_bytes(self.bytes_at(offset, 64)?)?;
        let size = dg.header.block_len;

        let links = vec![
            self.make_link("next_dg_addr", dg.next_dg_addr),
            self.make_link("first_cg_addr", dg.first_cg_addr),
            self.make_link("data_block_addr", dg.data_block_addr),
            self.make_link("comment_addr", dg.comment_addr),
        ];

        let index = self.dg_counter;
        self.dg_counter += 1;
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##DG".to_string(),
            description: format!("Data Group #{} (record_id_len={})", index, dg.record_id_len),
            links,
            extra: None,
        });

        self.walk_text_like(dg.comment_addr)?;

        // Walk all channel groups first so we know the record layout before we
        // describe the data block.
        let mut first_cg_record_size: Option<usize> = None;
        let mut first_cg_invalidation: u32 = 0;
        let mut cg_addr = dg.first_cg_addr;
        let mut cg_count = 0;
        while cg_addr != 0 {
            let (next, record_size, inval) = self.walk_channel_group(cg_addr, dg.record_id_len)?;
            if cg_count == 0 {
                first_cg_record_size = Some(record_size);
                first_cg_invalidation = inval;
            }
            cg_addr = next;
            cg_count += 1;
        }

        if dg.data_block_addr != 0 {
            self.walk_data_region(
                dg.data_block_addr,
                first_cg_record_size,
                first_cg_invalidation,
                dg.record_id_len,
            )?;
        }

        Ok(dg.next_dg_addr)
    }

    fn walk_channel_group(&mut self, offset: u64, record_id_len: u8) -> Result<(u64, usize, u32), MdfError> {
        if !self.visited.insert(offset) {
            return Ok((0, 0, 0));
        }
        let cg = ChannelGroupBlock::from_bytes(self.bytes_at(offset, 104)?)?;
        let size = cg.header.block_len;
        let record_size = (record_id_len as usize)
            .saturating_add(cg.samples_byte_nr as usize)
            .saturating_add(cg.invalidation_bytes_nr as usize);

        let mut links = vec![
            self.make_link("next_cg_addr", cg.next_cg_addr),
            self.make_link("first_ch_addr", cg.first_ch_addr),
            self.make_link("acq_name_addr", cg.acq_name_addr),
            self.make_link("acq_source_addr", cg.acq_source_addr),
            self.make_link("first_sample_reduction_addr", cg.first_sample_reduction_addr),
            self.make_link("comment_addr", cg.comment_addr),
        ];
        if cg.header.links_nr >= 7 {
            links.push(self.make_link("master_cg_addr", cg.master_cg_addr));
        }

        let index = self.cg_counter;
        self.cg_counter += 1;
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##CG".to_string(),
            description: format!(
                "Channel Group #{} (cycles={}, record={}B = {}B data + {}B inval + {}B record_id)",
                index, cg.cycles_nr, record_size, cg.samples_byte_nr, cg.invalidation_bytes_nr, record_id_len
            ),
            links,
            extra: Some(format!("flags=0x{:04x}, record_id={}", cg.flags, cg.record_id)),
        });

        self.walk_text_like(cg.acq_name_addr)?;
        self.walk_source(cg.acq_source_addr)?;
        self.walk_text_like(cg.comment_addr)?;

        let mut ch_addr = cg.first_ch_addr;
        while ch_addr != 0 {
            let next = self.walk_channel(ch_addr)?;
            ch_addr = next;
        }

        Ok((cg.next_cg_addr, record_size, cg.invalidation_bytes_nr))
    }

    fn walk_channel(&mut self, offset: u64) -> Result<u64, MdfError> {
        if !self.visited.insert(offset) {
            return Ok(0);
        }
        let cn = ChannelBlock::from_bytes(self.bytes_at(offset, 160)?)?;
        let size = cn.header.block_len;

        // Shown in the description; left out once the channels share too much.
        let name = (!self.names.is_spent())
            .then(|| read_text_at(self.data, cn.name_addr))
            .flatten()
            .filter(|name| self.names.take(name.len() as u64))
            .unwrap_or_default();

        let links = vec![
            self.make_link("next_ch_addr", cn.next_ch_addr),
            self.make_link("component_addr", cn.component_addr),
            self.make_link("name_addr", cn.name_addr),
            self.make_link("source_addr", cn.source_addr),
            self.make_link("conversion_addr", cn.conversion_addr),
            self.make_link("data", cn.data),
            self.make_link("unit_addr", cn.unit_addr),
            self.make_link("comment_addr", cn.comment_addr),
        ];
        let mut links = links;
        // Left out like the name: forged channels can overlap, each with 65,535.
        let attachments = match self.names.take(cn.attachment_addrs.len() as u64 * 100) {
            true => cn.attachment_addrs.as_slice(),
            false => &[],
        };
        for (i, &addr) in attachments.iter().enumerate() {
            links.push(self.make_link(&format!("attachment_addr[{i}]"), addr));
        }

        let index = self.cn_counter;
        self.cn_counter += 1;
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##CN".to_string(),
            description: format!(
                "Channel #{} '{}' (ch_type={}, sync={}, dtype={:?}, {}b @ byte={} bit={})",
                index, name, cn.channel_type, cn.sync_type, cn.data_type, cn.bit_count, cn.byte_offset, cn.bit_offset
            ),
            links,
            extra: Some(format!(
                "flags=0x{:08x}, pos_invalidation_bit={}, precision={}",
                cn.flags, cn.pos_invalidation_bit, cn.precision
            )),
        });

        self.walk_text_like(cn.name_addr)?;
        if self.peek_id(cn.component_addr).as_deref() == Some("##CA") {
            self.walk_array(cn.component_addr)?;
        }
        self.walk_source(cn.source_addr)?;
        self.walk_conversion(cn.conversion_addr)?;
        self.walk_text_like(cn.unit_addr)?;
        self.walk_text_like(cn.comment_addr)?;

        // VLSD channels reuse the `data` field to point at SD/DL chains.
        if cn.channel_type == 1 && cn.data != 0 {
            self.walk_data_region(cn.data, None, 0, 0)?;
        }

        Ok(cn.next_ch_addr)
    }

    fn walk_conversion(&mut self, offset: u64) -> Result<(), MdfError> {
        if offset == 0 {
            return Ok(());
        }
        if !self.visited.insert(offset) {
            return Ok(());
        }
        // One that cannot be parsed is listed with its error, and what it
        // refers to shows up as gaps.
        let bytes = self.bytes_at(offset, 24)?;
        let header = BlockHeader::from_bytes(bytes)?;
        let cc = match ConversionBlock::from_bytes(bytes) {
            Err(e) if header.id == "##CC" => {
                let size = header.block_len.clamp(24, bytes.len() as u64);
                self.blocks.push(BlockInfo {
                    offset,
                    end_offset: offset.saturating_add(size),
                    size,
                    block_type: header.id,
                    description: format!("Conversion (damaged: {e})"),
                    links: Vec::new(),
                    extra: None,
                });
                return Ok(());
            }
            parsed => parsed?,
        };
        let size = cc.header.block_len;

        let mut links = vec![
            self.make_link("cc_tx_name", cc.cc_tx_name.unwrap_or(0)),
            self.make_link("cc_md_unit", cc.cc_md_unit.unwrap_or(0)),
            self.make_link("cc_md_comment", cc.cc_md_comment.unwrap_or(0)),
            self.make_link("cc_cc_inverse", cc.cc_cc_inverse.unwrap_or(0)),
        ];
        for (i, l) in cc.cc_ref.iter().enumerate() {
            links.push(self.make_link(&format!("cc_ref[{}]", i), *l));
        }

        let extra = format!(
            "cc_val_count={}, cc_ref_count={}, cc_flags=0x{:04x}",
            cc.cc_val_count, cc.cc_ref_count, cc.cc_flags
        );

        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##CC".to_string(),
            description: format!("Conversion ({:?})", cc.cc_type),
            links,
            extra: Some(extra),
        });

        self.walk_text_like(cc.cc_tx_name.unwrap_or(0))?;
        self.walk_text_like(cc.cc_md_unit.unwrap_or(0))?;
        self.walk_text_like(cc.cc_md_comment.unwrap_or(0))?;
        self.nested(|w| w.walk_conversion(cc.cc_cc_inverse.unwrap_or(0)))?;
        for l in &cc.cc_ref {
            let id = self.peek_id(*l);
            match id.as_deref() {
                Some("##TX") | Some("##MD") => self.walk_text_like(*l)?,
                Some("##CC") => self.nested(|w| w.walk_conversion(*l))?,
                _ => {}
            }
        }
        Ok(())
    }

    /// A `##CA` channel array block (and a nested `##CA` composition).
    fn walk_array(&mut self, offset: u64) -> Result<(), MdfError> {
        if offset == 0 || !self.visited.insert(offset) {
            return Ok(());
        }
        // A `##CA` the readers cannot parse leaves its channel unexpanded
        // there; here it stays unlisted (its bytes show up as a gap) rather
        // than failing the whole layout.
        let Some(ca) = self
            .bytes_at(offset, 24)
            .ok()
            .and_then(|b| ChannelArrayBlock::from_bytes(b).ok())
        else {
            return Ok(());
        };
        let size = ca.header.block_len;
        let mut links = vec![self.make_link("ca_composition", ca.composition_addr)];
        for (i, l) in ca.links.iter().enumerate() {
            links.push(self.make_link(&format!("ca_link[{}]", i + 1), *l));
        }
        let dims: Vec<String> = ca.dim_sizes.iter().map(|d| d.to_string()).collect();
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##CA".to_string(),
            description: format!(
                "Channel array [{}] (ca_type={}, storage={})",
                dims.join("x"),
                ca.array_type,
                ca.storage
            ),
            links,
            extra: Some(format!(
                "ca_flags=0x{:08x}, byte_offset_base={}, inval_bit_pos_base={}",
                ca.flags, ca.byte_offset_base, ca.inval_bit_pos_base
            )),
        });
        if self.peek_id(ca.composition_addr).as_deref() == Some("##CA") {
            self.nested(|w| w.walk_array(ca.composition_addr))?;
        }
        // Axis conversions (`ca_cc_axis_conversion`) are only reachable from
        // here; the other links point at ##DG/##CG/##CN blocks walked
        // elsewhere, or at DG-template data.
        for &l in &ca.links {
            if self.peek_id(l).as_deref() == Some("##CC") {
                self.walk_conversion(l)?;
            }
        }
        Ok(())
    }

    fn walk_source(&mut self, offset: u64) -> Result<(), MdfError> {
        if offset == 0 {
            return Ok(());
        }
        if !self.visited.insert(offset) {
            return Ok(());
        }
        let si = SourceBlock::from_bytes(self.bytes_at(offset, 24)?)?;
        let size = si.header.block_len;

        let links = vec![
            self.make_link("name_addr", si.name_addr),
            self.make_link("path_addr", si.path_addr),
            self.make_link("comment_addr", si.comment_addr),
        ];
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##SI".to_string(),
            description: format!(
                "Source (type={}, bus_type={}, flags=0x{:02x})",
                si.source_type, si.bus_type, si.flags
            ),
            links,
            extra: None,
        });

        self.walk_text_like(si.name_addr)?;
        self.walk_text_like(si.path_addr)?;
        self.walk_text_like(si.comment_addr)?;
        Ok(())
    }

    fn walk_text_like(&mut self, offset: u64) -> Result<(), MdfError> {
        if offset == 0 {
            return Ok(());
        }
        if !self.visited.insert(offset) {
            return Ok(());
        }
        let Ok(block) = self.bytes_at(offset, 24) else {
            return Ok(());
        };
        let header = BlockHeader::from_bytes(block)?;
        match header.id.as_str() {
            "##TX" => {
                let tx = TextBlock::from_bytes(block)?;
                let preview = preview_string(&tx.text, 48);
                self.blocks.push(BlockInfo {
                    offset,
                    end_offset: offset.saturating_add(header.block_len),
                    size: header.block_len,
                    block_type: "##TX".to_string(),
                    description: format!("Text: \"{}\" ({} chars)", preview, tx.text.chars().count()),
                    links: Vec::new(),
                    extra: None,
                });
            }
            "##MD" => {
                let md = MetadataBlock::from_bytes(block)?;
                let preview = preview_string(&md.xml.replace('\n', " "), 48);
                self.blocks.push(BlockInfo {
                    offset,
                    end_offset: offset.saturating_add(header.block_len),
                    size: header.block_len,
                    block_type: "##MD".to_string(),
                    description: format!("Metadata (XML, {} chars): {}", md.xml.len(), preview),
                    links: Vec::new(),
                    extra: None,
                });
            }
            _ => {
                // Unknown ID - record the raw block so we don't pretend it
                // isn't there.
                self.blocks.push(BlockInfo {
                    offset,
                    end_offset: offset.saturating_add(header.block_len),
                    size: header.block_len,
                    block_type: header.id.clone(),
                    description: "Unknown block (not walked further)".to_string(),
                    links: Vec::new(),
                    extra: None,
                });
            }
        }
        Ok(())
    }

    fn walk_data_region(
        &mut self,
        offset: u64,
        record_size: Option<usize>,
        invalidation_bytes_nr: u32,
        record_id_len: u8,
    ) -> Result<(), MdfError> {
        // A list may continue in thousands of blocks: follow `next` links in
        // a loop, not by recursion.
        let mut offset = offset;
        while offset != 0 {
            offset = self.walk_data_block(offset, record_size, invalidation_bytes_nr, record_id_len)?;
        }
        Ok(())
    }

    /// One block of a data region; returns the next block of its chain (0 =
    /// end).
    fn walk_data_block(
        &mut self,
        offset: u64,
        record_size: Option<usize>,
        invalidation_bytes_nr: u32,
        record_id_len: u8,
    ) -> Result<u64, MdfError> {
        let id = self.peek_id(offset).unwrap_or_default();
        match id.as_str() {
            "##DT" | "##DV" | "##DI" | "##RD" | "##RV" => {
                self.record_simple_data_block(offset, &id, record_size, invalidation_bytes_nr, record_id_len)?;
            }
            "##SD" => {
                self.record_signal_data_block(offset)?;
            }
            "##DL" => {
                return self.walk_data_list(offset, record_size, invalidation_bytes_nr, record_id_len);
            }
            "##LD" => {
                return self.walk_list_data(offset);
            }
            "##DZ" => {
                self.record_compressed_block(offset, record_size)?;
            }
            "##HL" => {
                return self.walk_header_list(offset);
            }
            "" => {}
            other => {
                // Unrecognised data block id - record it flat.
                if self.visited.insert(offset)
                    && let Ok(block) = self.bytes_at(offset, 24)
                {
                    let header = BlockHeader::from_bytes(block)?;
                    self.blocks.push(BlockInfo {
                        offset,
                        end_offset: offset.saturating_add(header.block_len),
                        size: header.block_len,
                        block_type: other.to_string(),
                        description: "Unknown data block".to_string(),
                        links: Vec::new(),
                        extra: None,
                    });
                }
            }
        }
        Ok(0)
    }

    fn record_simple_data_block(
        &mut self,
        offset: u64,
        id: &str,
        record_size: Option<usize>,
        invalidation_bytes_nr: u32,
        record_id_len: u8,
    ) -> Result<(), MdfError> {
        if !self.visited.insert(offset) {
            return Ok(());
        }
        let header = BlockHeader::from_bytes(self.bytes_at(offset, 24)?)?;
        let size = header.block_len;
        let payload = size.saturating_sub(24);

        let extra = match record_size {
            Some(rs) if rs > 0 => {
                let records = payload / rs as u64;
                let leftover = payload % rs as u64;
                Some(format!(
                    "payload={} bytes, header=24 bytes, record layout = {}B (record_id={}B + data + invalidation={}B), records={}{}",
                    payload,
                    rs,
                    record_id_len,
                    invalidation_bytes_nr,
                    records,
                    if leftover > 0 {
                        format!(", trailing={}B", leftover)
                    } else {
                        String::new()
                    }
                ))
            }
            _ => Some(format!("payload={} bytes (header=24 bytes)", payload)),
        };

        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: id.to_string(),
            description: format!("Data block ({} payload bytes)", payload),
            links: Vec::new(),
            extra,
        });
        Ok(())
    }

    fn record_signal_data_block(&mut self, offset: u64) -> Result<(), MdfError> {
        if !self.visited.insert(offset) {
            return Ok(());
        }
        let header = BlockHeader::from_bytes(self.bytes_at(offset, 24)?)?;
        let size = header.block_len;
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##SD".to_string(),
            description: format!("Signal data (VLSD stream, {} payload bytes)", size.saturating_sub(24)),
            links: Vec::new(),
            extra: None,
        });
        Ok(())
    }

    fn walk_data_list(
        &mut self,
        offset: u64,
        record_size: Option<usize>,
        invalidation_bytes_nr: u32,
        record_id_len: u8,
    ) -> Result<u64, MdfError> {
        if !self.visited.insert(offset) {
            return Ok(0);
        }
        let dl = DataListBlock::from_bytes(self.bytes_at(offset, 24)?)?;
        let size = dl.header.block_len;

        let mut links = vec![self.make_link("next", dl.next)];
        for (i, l) in dl.data_links.iter().enumerate() {
            links.push(self.make_link(&format!("data_links[{}]", i), *l));
        }

        let desc = format!(
            "Data List ({} fragments{})",
            dl.data_block_nr,
            if dl.flags & 1 != 0 {
                format!(", equal_length={}B", dl.data_block_len.unwrap_or(0))
            } else {
                String::new()
            }
        );

        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##DL".to_string(),
            description: desc,
            links,
            extra: Some(format!("flags=0x{:02x}", dl.flags)),
        });

        for l in dl.data_links.iter() {
            self.nested(|w| w.walk_data_region(*l, record_size, invalidation_bytes_nr, record_id_len))?;
        }
        Ok(dl.next)
    }

    /// An MDF 4.2 `##LD` list: its `##DV` data blocks and, when present,
    /// the matching `##DI` invalidation blocks.
    fn walk_list_data(&mut self, offset: u64) -> Result<u64, MdfError> {
        if !self.visited.insert(offset) {
            return Ok(0);
        }
        let ld = ListDataBlock::from_bytes(self.bytes_at(offset, 24)?)?;
        let size = ld.header.block_len;
        let mut links = vec![self.make_link("next", ld.next)];
        for (i, l) in ld.data_links.iter().enumerate() {
            links.push(self.make_link(&format!("data_links[{}]", i), *l));
        }
        for (i, l) in ld.invalidation_links.iter().enumerate() {
            links.push(self.make_link(&format!("invalidation_links[{}]", i), *l));
        }
        let desc = format!(
            "List Data ({} data blocks{}{})",
            ld.data_links.len(),
            if ld.has_invalidation() {
                " + invalidation blocks"
            } else {
                ""
            },
            match ld.equal_sample_count {
                Some(n) => format!(", equal_samples={}", n),
                None => String::new(),
            }
        );
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##LD".to_string(),
            description: desc,
            links,
            extra: Some(format!("flags=0x{:08x}", ld.flags)),
        });
        // ##DV / ##DI blocks hold data or invalidation bytes only: no record
        // layout to describe.
        for l in ld.data_links.iter().chain(&ld.invalidation_links) {
            self.nested(|w| w.walk_data_region(*l, None, 0, 0))?;
        }
        Ok(ld.next)
    }

    /// A `##DZ` block: what it replaces, how it is compressed and its sizes
    /// (read from its fixed fields; the data is not inflated).
    fn record_compressed_block(&mut self, offset: u64, record_size: Option<usize>) -> Result<(), MdfError> {
        if !self.visited.insert(offset) {
            return Ok(());
        }
        let bytes = self.bytes_at(offset, DZ_HEADER_LEN)?;
        let header = BlockHeader::from_bytes(bytes)?;
        let info = DzInfo::from_bytes(bytes)?;
        let zip = match info.zip_type {
            0 => "deflate".to_string(),
            1 => format!("transposition ({} columns) + deflate", info.zip_parameter),
            other => format!("zip type {other}"),
        };
        let ratio = if info.data_length > 0 {
            format!(", ratio {:.1}:1", info.org_data_length as f64 / info.data_length as f64)
        } else {
            String::new()
        };
        let records = match record_size {
            Some(rs) if rs > 0 && info.org_block_type == *b"DT" => {
                format!(", records={}", info.org_data_length / rs as u64)
            }
            _ => String::new(),
        };
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(header.block_len),
            size: header.block_len,
            block_type: "##DZ".to_string(),
            description: format!(
                "Compressed {} block ({} -> {} bytes)",
                info.org_block_id(),
                info.org_data_length,
                info.data_length
            ),
            links: Vec::new(),
            extra: Some(format!("{zip}{ratio}{records}")),
        });
        Ok(())
    }

    /// A `##HL` block (header of a list of compressed blocks) and its list.
    fn walk_header_list(&mut self, offset: u64) -> Result<u64, MdfError> {
        if !self.visited.insert(offset) {
            return Ok(0);
        }
        let hl = HeaderListBlock::from_bytes(self.bytes_at(offset, 40)?)?;
        let size = hl.header.block_len;
        self.blocks.push(BlockInfo {
            offset,
            end_offset: offset.saturating_add(size),
            size,
            block_type: "##HL".to_string(),
            description: format!(
                "Header List (compressed data list, zip type {}{})",
                hl.zip_type,
                if hl.flags & 1 != 0 { ", equal length" } else { "" }
            ),
            links: vec![self.make_link("first_dl", hl.first_dl)],
            extra: Some(format!("flags=0x{:04x}", hl.flags)),
        });
        Ok(hl.first_dl)
    }

    fn make_link(&self, name: &str, target: u64) -> LinkInfo {
        LinkInfo {
            name: name.to_string(),
            target,
            target_type: self.peek_id(target),
        }
    }
}

/// The text of the `##TX` / `##MD` block at `addr`, if it can be read.
fn read_text_at(data: &[u8], addr: u64) -> Option<String> {
    read_string_block(data, addr).ok().flatten()
}

fn preview_string(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let taken: String = s.chars().take(max_chars).collect();
        format!("{}...", taken)
    }
}
