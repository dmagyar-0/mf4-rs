use std::collections::HashMap;

use byteorder::{BigEndian, ByteOrder, LittleEndian};
use md5::{Digest, Md5};

use crate::blocks::common::{BlockParse, DataType, block_at, read_string_block};
use crate::blocks::conversion::ConversionBlock;
use crate::cut::{clone_block_to_writer, copy_attachments_to_writer, copy_file_history_to_writer};
use crate::error::MdfError;
use crate::output_file::replace_file;
use crate::parsing::decoder::{DecodedValue, decode_channel_value};
use crate::parsing::mdf_file::MdfFile;
use crate::parsing::raw_channel::vlsd_payload;
use crate::parsing::record_stream::VlsdStream;
use crate::writer::MdfWriter;

#[derive(Debug, Clone)]
struct ChannelMeta {
    name: Option<String>,
    data_type: DataType,
    bit_offset: u8,
    byte_offset: u32,
    bit_count: u32,
    channel_type: u8,
    sync_type: u8,
    /// Whether the source channel was VLSD (channel_type == 1 && data != 0).
    /// The raw `data` address differs between source files, so equality is
    /// reduced to a boolean.
    is_vlsd: bool,
    /// Structural fingerprint of the conversion chain (type, coefficients and
    /// referenced text contents, recursively). Two channels only match when
    /// their conversions are equivalent — otherwise physically incompatible
    /// raw streams would be concatenated under one scaling.
    conv_fingerprint: Fingerprint,
    unit: Option<String>,
    // Source-file link addresses, cloned into the output on write.
    conversion_addr: u64,
    unit_addr: u64,
    comment_addr: u64,
    source_addr: u64,
    /// Source `##AT` addresses the channel references (`cn_at_reference`).
    attachment_addrs: Vec<u64>,
}

impl ChannelMeta {
    fn matches(&self, other: &Self) -> bool {
        self.name == other.name
            && self.data_type == other.data_type
            && self.bit_offset == other.bit_offset
            && self.byte_offset == other.byte_offset
            && self.bit_count == other.bit_count
            && self.channel_type == other.channel_type
            && self.sync_type == other.sync_type
            && self.is_vlsd == other.is_vlsd
            && self.conv_fingerprint == other.conv_fingerprint
            && self.unit == other.unit
    }
}

#[derive(Debug, Clone)]
struct GroupMeta {
    /// Acquisition name of the source group (kept, but not part of `matches`).
    name: Option<String>,
    /// `##SI` acquisition source of the source group (kept, not matched).
    acq_source_addr: u64,
    record_id_len: u8,
    channels: Vec<ChannelMeta>,
}

impl GroupMeta {
    fn matches(&self, other: &Self) -> bool {
        self.record_id_len == other.record_id_len
            && self.channels.len() == other.channels.len()
            && self
                .channels
                .iter()
                .zip(other.channels.iter())
                .all(|(a, b)| a.matches(b))
    }
}

struct MergedGroup {
    meta: GroupMeta,
    data: Vec<Vec<DecodedValue>>, // per channel
    /// Which input file (0 or 1) supplies the metadata blocks
    /// (conversion/unit/comment/source) cloned into the output.
    src_file: usize,
}

/// Structural fingerprints of a file's conversions: two channels, also of
/// different files, share an equivalent conversion when they are equal.
struct Fingerprints<'a> {
    mmap: &'a [u8],
    /// By block address; `None` while the block is being visited. Each block
    /// is read once, however often conversions refer to it.
    known: HashMap<u64, Option<Fingerprint>>,
}

type Fingerprint = [u8; 16];

impl<'a> Fingerprints<'a> {
    fn new(mmap: &'a [u8]) -> Self {
        Fingerprints {
            mmap,
            known: HashMap::new(),
        }
    }

    /// A digest of the block at `addr`: a conversion's type, the bit patterns
    /// of its coefficients and the fingerprints of the blocks it refers to, or
    /// a text's contents. No block, a cycle and a chain deeper than any that
    /// can be read all give the same value.
    fn of(&mut self, addr: u64, depth: usize) -> Result<Fingerprint, MdfError> {
        const NOTHING: Fingerprint = [0; 16];
        if addr == 0 || depth > 32 {
            return Ok(NOTHING);
        }
        if let Some(known) = self.known.get(&addr) {
            return Ok(known.unwrap_or(NOTHING));
        }
        self.known.insert(addr, None);
        let mut digest = Md5::new();
        // A link outside the file contributes nothing.
        if let Ok((header, block)) = block_at(self.mmap, addr) {
            match header.id.as_str() {
                "##TX" | "##MD" => {
                    digest.update(b"T");
                    digest.update(&block[24..]);
                }
                "##CC" => {
                    let cc = ConversionBlock::from_bytes(block)?;
                    digest.update([b'C', cc.cc_type.to_u8()]);
                    digest.update((cc.cc_val.len() as u64).to_le_bytes());
                    for v in &cc.cc_val {
                        digest.update(v.to_bits().to_le_bytes());
                    }
                    for &r in &cc.cc_ref {
                        digest.update(self.of(r, depth + 1)?);
                    }
                }
                _ => {}
            }
        }
        let fingerprint = digest.finalize().into();
        self.known.insert(addr, Some(fingerprint));
        Ok(fingerprint)
    }
}

fn vlsd_payload_to_value(bytes: &[u8], data_type: &DataType) -> DecodedValue {
    match data_type {
        DataType::StringUtf8 => match std::str::from_utf8(bytes) {
            Ok(s) => DecodedValue::String(s.trim_end_matches('\0').to_string()),
            Err(_) => DecodedValue::String(String::from("<Invalid UTF8>")),
        },
        DataType::StringLatin1 => {
            let s: String = bytes.iter().map(|&b| b as char).collect();
            DecodedValue::String(s.trim_end_matches('\0').to_string())
        }
        DataType::StringUtf16LE => {
            if !bytes.len().is_multiple_of(2) {
                return DecodedValue::String(String::from("<Invalid UTF16LE>"));
            }
            let u16_data: Vec<u16> = bytes.chunks_exact(2).map(LittleEndian::read_u16).collect();
            match String::from_utf16(&u16_data) {
                Ok(s) => DecodedValue::String(s.trim_end_matches('\0').to_string()),
                Err(_) => DecodedValue::String(String::from("<Invalid UTF16LE>")),
            }
        }
        DataType::StringUtf16BE => {
            if !bytes.len().is_multiple_of(2) {
                return DecodedValue::String(String::from("<Invalid UTF16BE>"));
            }
            let u16_data: Vec<u16> = bytes.chunks_exact(2).map(BigEndian::read_u16).collect();
            match String::from_utf16(&u16_data) {
                Ok(s) => DecodedValue::String(s.trim_end_matches('\0').to_string()),
                Err(_) => DecodedValue::String(String::from("<Invalid UTF16BE>")),
            }
        }
        DataType::MimeSample => DecodedValue::MimeSample(bytes.to_vec()),
        DataType::MimeStream => DecodedValue::MimeStream(bytes.to_vec()),
        _ => DecodedValue::ByteArray(bytes.to_vec()),
    }
}

fn collect_groups(file: &MdfFile, src_file: usize) -> Result<Vec<MergedGroup>, MdfError> {
    let mut groups = Vec::new();
    let mmap = &file.mmap;
    let mut fingerprints = Fingerprints::new(mmap);
    for dg in &file.data_groups {
        let record_id_len = dg.block.record_id_len;
        for cg in &dg.channel_groups {
            if dg.stored_invalidation_bytes(cg, mmap)? > 0 {
                return Err(MdfError::BlockSerializationError(
                    "merge: channel groups with invalidation bytes are not supported \
                     (per-sample validity would be silently dropped)"
                        .into(),
                ));
            }
            let mut metas = Vec::new();
            for ch in &cg.raw_channels {
                let name = match &ch.block.name {
                    // An array element's own name (`Name[i]`).
                    Some(name) => Some(name.clone()),
                    None => read_string_block(mmap, ch.block.name_addr)?,
                };
                let unit = read_string_block(mmap, ch.block.unit_addr)?;
                metas.push(ChannelMeta {
                    name,
                    data_type: ch.block.data_type.clone(),
                    bit_offset: ch.block.bit_offset,
                    byte_offset: ch.block.byte_offset,
                    bit_count: ch.block.bit_count,
                    channel_type: ch.block.channel_type,
                    sync_type: ch.block.sync_type,
                    is_vlsd: ch.block.channel_type == 1 && ch.block.data != 0,
                    conv_fingerprint: fingerprints.of(ch.block.conversion_addr, 0)?,
                    unit,
                    conversion_addr: ch.block.conversion_addr,
                    unit_addr: ch.block.unit_addr,
                    comment_addr: ch.block.comment_addr,
                    source_addr: ch.block.source_addr,
                    attachment_addrs: ch.block.attachment_addrs.clone(),
                });
            }
            let mut data: Vec<Vec<DecodedValue>> = metas.iter().map(|_| Vec::new()).collect();
            // Records split between two data blocks are reassembled.
            let sections = dg.record_sections(cg, mmap)?;
            // One pass per channel: inflate compressed blocks once (the
            // decoded values of the whole group are held anyway).
            sections.keep_inflated()?;
            for (idx, ch) in cg.raw_channels.iter().enumerate() {
                let is_vlsd = ch.block.channel_type == 1 && ch.block.data != 0;
                if is_vlsd {
                    // One payload per record, located by the record's offset.
                    let stream = VlsdStream::new(mmap, ch.block.data)?;
                    let values = &mut data[idx];
                    sections.for_each(0, sections.record_count(), |record| {
                        let payload = vlsd_payload(
                            &ch.block,
                            record,
                            record_id_len as usize,
                            cg.block.samples_byte_nr,
                            &stream,
                        )?;
                        values.push(vlsd_payload_to_value(&payload, &ch.block.data_type));
                        Ok(())
                    })?;
                } else {
                    let values = &mut data[idx];
                    sections.for_each(0, sections.record_count(), |record| {
                        values.push(
                            decode_channel_value(record, record_id_len as usize, &ch.block)
                                .unwrap_or(DecodedValue::Unknown),
                        );
                        Ok(())
                    })?;
                }
            }
            groups.push(MergedGroup {
                meta: GroupMeta {
                    name: read_string_block(mmap, cg.block.acq_name_addr)?,
                    acq_source_addr: cg.block.acq_source_addr,
                    record_id_len,
                    channels: metas,
                },
                data,
                src_file,
            });
        }
    }
    Ok(groups)
}

/// Merge two MDF files into a new file.
///
/// Channel groups that share the same layout — channel names, data types,
/// offsets, bit counts, channel/sync types, **units and conversions** — are
/// concatenated; groups that do not match are appended as separate groups.
/// Conversion, unit, comment and source blocks are cloned recursively into
/// the output, so merged channels keep their physical scaling and metadata.
///
/// Master/time channel values are concatenated verbatim (no re-basing of the
/// second file's time axis); the output's header start time is taken from
/// `first`. Files using invalidation bits are rejected.
///
/// The `##FH` file history is `first`'s history followed by one "merged"
/// entry; `second`'s history entries are not carried over (MDF 4 allows one
/// history chain, which belongs to the header taken from `first`).
///
/// # Arguments
/// * `output` - Path for the merged file
/// * `first` - Path to the first input file
/// * `second` - Path to the second input file
///
/// The output is written to a temporary file in its directory and renamed when
/// it is complete, so `output` may be one of the inputs, and a failed merge
/// leaves an existing output file as it was.
///
/// # Returns
/// `Ok(())` on success or an [`MdfError`] otherwise.
pub fn merge_files(output: &str, first: &str, second: &str) -> Result<(), MdfError> {
    replace_file(output.as_ref(), &[first.as_ref(), second.as_ref()], |file| {
        merge_to_file(file, first, second)
    })
}

fn merge_to_file(output: std::fs::File, first: &str, second: &str) -> Result<(), MdfError> {
    let mdf1 = MdfFile::parse_from_file(first)?;
    let mdf2 = MdfFile::parse_from_file(second)?;
    mdf1.reject_remote_masters("merge")?;
    mdf2.reject_remote_masters("merge")?;

    let mut groups = collect_groups(&mdf1, 0)?;
    let other_groups = collect_groups(&mdf2, 1)?;

    for og in other_groups {
        if let Some(g1) = groups.iter_mut().find(|g| g.meta.matches(&og.meta)) {
            for (vals1, vals2) in g1.data.iter_mut().zip(og.data) {
                vals1.extend(vals2);
            }
        } else {
            groups.push(og);
        }
    }

    let mut writer = MdfWriter::from_file(output);
    writer.init_mdf_file_with_history("merged from two files")?;
    writer.set_start_time_with(
        mdf1.header.abs_time,
        mdf1.header.tz_offset,
        mdf1.header.daylight_save_time,
        mdf1.header.time_flags,
        mdf1.header.time_quality,
    )?;

    let mmaps: [&[u8]; 2] = [&mdf1.mmap, &mdf2.mmap];
    // One clone-cache per source file: block addresses are only unique within
    // a single input file.
    let mut caches: [HashMap<u64, u64>; 2] = [HashMap::new(), HashMap::new()];

    // The output takes the first file's header, so it keeps that file's
    // history (plus the merge entry).
    copy_file_history_to_writer(&mut writer, mmaps[0], mdf1.header.file_history_addr, &mut caches[0])?;

    // Both files' attachments, before any data block is opened (an
    // attachment of the second file identical to one of the first is written
    // once); per file, source ##AT address -> output address.
    let mut first_written = Vec::new();
    let mut attachment_maps = Vec::with_capacity(2);
    for (i, mdf) in [&mdf1, &mdf2].into_iter().enumerate() {
        let (map, written) = copy_attachments_to_writer(
            &mut writer,
            mmaps[i],
            mdf.header.first_attachment_addr,
            &mut caches[i],
            &mut first_written,
        )?;
        if i == 0 {
            first_written = written;
        }
        attachment_maps.push(map);
    }

    for group in groups {
        let cg_id = writer.add_channel_group_with(None, |_| {})?;
        // Groups are addressed by name; keep the source group's.
        if let Some(name) = &group.meta.name {
            writer.set_channel_group_name(&cg_id, name)?;
        }
        let src_mmap = mmaps[group.src_file];
        let cache = &mut caches[group.src_file];
        let attachment_map = &attachment_maps[group.src_file];
        // ... and its acquisition source (`cg_si_acq_source`, CG link offset 48).
        let new_acq_source = clone_block_to_writer(&mut writer, src_mmap, group.meta.acq_source_addr, cache)?;
        if new_acq_source != 0 {
            let cg_pos = writer
                .get_block_position(&cg_id)
                .ok_or_else(|| MdfError::BlockLinkError(format!("cg '{}' not found", cg_id)))?;
            writer.update_link(cg_pos + 48, new_acq_source)?;
        }
        let mut last_cn: Option<String> = None;
        for ch in &group.meta.channels {
            // Offsets are copied from the source layout; a channel at byte 0
            // that is not first in the list must keep its offset.
            let id = writer.add_channel_preserving_offsets(&cg_id, last_cn.as_deref(), |cn| {
                cn.data_type = ch.data_type.clone();
                if let Some(n) = &ch.name {
                    cn.name = Some(n.clone());
                }
                cn.sync_type = ch.sync_type;
                cn.attachment_addrs = ch
                    .attachment_addrs
                    .iter()
                    .filter_map(|a| attachment_map.get(a).copied())
                    .collect();
                if ch.is_vlsd {
                    cn.channel_type = 1;
                    // Non-zero placeholder so `start_data_block` recognises this
                    // channel as VLSD; `finish_data_block` will overwrite the
                    // link with the real ##SD address.
                    cn.data = 1;
                    cn.bit_offset = 0;
                    cn.byte_offset = ch.byte_offset;
                    cn.bit_count = 64;
                } else {
                    cn.channel_type = ch.channel_type;
                    cn.bit_offset = ch.bit_offset;
                    cn.byte_offset = ch.byte_offset;
                    cn.bit_count = ch.bit_count;
                }
            })?;

            // Clone conversion/unit/comment/source blocks from the source
            // file and patch the channel's links (CN link offsets: source 48,
            // conversion 56, unit 72, comment 80 — same as cut).
            let cn_pos = writer
                .get_block_position(&id)
                .ok_or_else(|| MdfError::BlockLinkError(format!("cn '{}' not found", id)))?;
            let new_source = clone_block_to_writer(&mut writer, src_mmap, ch.source_addr, cache)?;
            if new_source != 0 {
                writer.update_link(cn_pos + 48, new_source)?;
            }
            let new_conv = clone_block_to_writer(&mut writer, src_mmap, ch.conversion_addr, cache)?;
            if new_conv != 0 {
                writer.update_link(cn_pos + 56, new_conv)?;
            }
            let new_unit = clone_block_to_writer(&mut writer, src_mmap, ch.unit_addr, cache)?;
            if new_unit != 0 {
                writer.update_link(cn_pos + 72, new_unit)?;
            }
            let new_comment = clone_block_to_writer(&mut writer, src_mmap, ch.comment_addr, cache)?;
            if new_comment != 0 {
                writer.update_link(cn_pos + 80, new_comment)?;
            }
            last_cn = Some(id);
        }
        writer.start_data_block_for_cg(&cg_id, group.meta.record_id_len)?;
        let record_count = group.data.first().map(|v| v.len()).unwrap_or(0);
        for i in 0..record_count {
            let mut vals = Vec::new();
            for (ci, ch_data) in group.data.iter().enumerate() {
                let v = ch_data.get(i).cloned().ok_or_else(|| {
                    MdfError::BlockSerializationError(format!(
                        "merge: channel {} has {} values but the group has {} records",
                        ci,
                        ch_data.len(),
                        record_count
                    ))
                })?;
                vals.push(v);
            }
            writer.write_record(&cg_id, &vals)?;
        }
        writer.finish_data_block(&cg_id)?;
    }

    writer.finalize()
}
