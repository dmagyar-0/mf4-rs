//! Copying from one MDF file into another without decoding: metadata blocks,
//! attachments, the file history, and the records of whole channel groups.
//! Cut and merge are thin layers over [`copy_group`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use crate::api::channel::{Channel, PreparedChannel};
use crate::blocks::channel_block::{CN_DATA_LINK, CN_FLAG_RANGE_VALID, CN_FLAGS_INVALIDATION, ChannelBlock};
use crate::blocks::common::{BlockParse, DataType, block_at};
use crate::blocks::conversion::{ConversionBlock, ConversionType};
use crate::blocks::limits::{CopyBudget, MAX_COPY_DEPTH};
use crate::blocks::source_block::SourceBlock;
use crate::error::MdfError;
use crate::parsing::decoder::{check_value_validity, vlsd_offset};
use crate::parsing::mdf_file::MdfFile;
use crate::parsing::raw_channel::RawChannel;
use crate::parsing::raw_channel_group::RawChannelGroup;
use crate::parsing::raw_data_group::RawDataGroup;
use crate::parsing::record_stream::MAX_UNBACKED_RECORDS;
use crate::parsing::record_stream::{RecordSections, VlsdStream};
use crate::writer::MdfWriter;

/// A file that is copied from, with what was copied already.
pub(crate) struct SourceFile<'a> {
    mdf: &'a MdfFile,
    /// Address of each copied metadata block and of its copy, so that a block
    /// used in several places is written once.
    copies: Copies,
    /// The same for `##AT` blocks.
    attachments: HashMap<u64, u64>,
    /// Records whose number nothing confirms that may still be copied.
    unbacked: u64,
    /// Nanoseconds by which this recording starts after the output does.
    later_by: u64,
}

impl<'a> SourceFile<'a> {
    pub(crate) fn new(mdf: &'a MdfFile) -> Self {
        SourceFile {
            mdf,
            copies: Copies::default(),
            attachments: HashMap::new(),
            unbacked: MAX_UNBACKED_RECORDS,
            later_by: 0,
        }
    }

    /// Add `nanoseconds` to all times of this file's groups.
    pub(crate) fn delay_times(&mut self, nanoseconds: u64) {
        self.later_by = nanoseconds;
    }

    /// Give the output this file's start time, start angle and distance, and
    /// comment.
    pub(crate) fn copy_header(&mut self, writer: &mut MdfWriter) -> Result<(), MdfError> {
        let header = &self.mdf.header;
        writer.set_start_time_with(
            header.abs_time,
            header.tz_offset,
            header.daylight_save_time,
            header.time_flags,
            header.time_quality,
        )?;
        let comment = self.copy_block(writer, header.comment_addr)?;
        writer.set_header_details(comment, header.flags, header.start_angle, header.start_distance)
    }

    /// Copy the file history in front of the writer's own entry.
    pub(crate) fn copy_history(&mut self, writer: &mut MdfWriter) -> Result<(), MdfError> {
        copy_file_history_to_writer(
            writer,
            &self.mdf.mmap,
            self.mdf.header.file_history_addr,
            &mut self.copies,
        )
    }

    /// Copy the attachments, before any group. One equal to an entry of
    /// `reuse` is not written again. Returns the ones written, for the `reuse`
    /// of another file.
    pub(crate) fn copy_attachments(
        &mut self,
        writer: &mut MdfWriter,
        reuse: &mut Vec<(AttachmentKey, u64)>,
    ) -> Result<Vec<(AttachmentKey, u64)>, MdfError> {
        let first = self.mdf.header.first_attachment_addr;
        let (map, written) = copy_attachments_to_writer(writer, &self.mdf.mmap, first, &mut self.copies, reuse)?;
        self.attachments = map;
        Ok(written)
    }

    fn copy_block(&mut self, writer: &mut MdfWriter, addr: u64) -> Result<u64, MdfError> {
        clone_block_to_writer(writer, &self.mdf.mmap, addr, &mut self.copies)
    }

    /// Copy a channel's conversion. One that no reader can use is an error:
    /// without the conversion the raw values would pass for physical ones.
    fn copy_conversion(&mut self, writer: &mut MdfWriter, addr: u64) -> Result<u64, MdfError> {
        let copy = self.copy_block(writer, addr)?;
        if copy == 0 && addr != 0 {
            let (header, _) = block_at(&self.mdf.mmap, addr)?;
            return Err(match header.id.as_str() {
                "##CC" => MdfError::ConversionChainCycle { address: addr },
                _ => MdfError::BlockIDError {
                    actual: header.id,
                    expected: "##CC".to_string(),
                },
            });
        }
        Ok(copy)
    }

    /// `channel` with links to copies of the blocks it refers to, and without
    /// a link to signal data.
    fn copy_channel_links(&mut self, writer: &mut MdfWriter, channel: &ChannelBlock) -> Result<ChannelBlock, MdfError> {
        // An array element has a name of its own instead of a block.
        let name_addr = match channel.name {
            Some(_) => 0,
            None => self.copy_block(writer, channel.name_addr)?,
        };
        Ok(ChannelBlock {
            next_ch_addr: 0,
            component_addr: 0,
            name_addr,
            source_addr: self.copy_block(writer, channel.source_addr)?,
            conversion_addr: self.copy_conversion(writer, channel.conversion_addr)?,
            data: 0,
            unit_addr: self.copy_block(writer, channel.unit_addr)?,
            comment_addr: self.copy_block(writer, channel.comment_addr)?,
            attachment_addrs: channel
                .attachment_addrs
                .iter()
                .filter_map(|a| self.attachments.get(a).copied())
                .collect(),
            conversion: None,
            ..channel.clone()
        })
    }
}

/// A channel group of one of the source files.
#[derive(Clone, Copy)]
pub(crate) struct Group<'a> {
    /// Position of its file among the source files.
    pub(crate) file: usize,
    pub(crate) mdf: &'a MdfFile,
    pub(crate) data: &'a RawDataGroup,
    pub(crate) raw: &'a RawChannelGroup,
}

/// The channel groups of `mdf`, the `file`-th source file. `operation` is
/// named in the error for unsorted data groups, whose records of several
/// channel groups are mixed. So are groups that share too many data blocks: each
/// gets a copy, so a small file could make an output of any size.
pub(crate) fn groups<'a>(mdf: &'a MdfFile, file: usize, operation: &str) -> Result<Vec<Group<'a>>, MdfError> {
    let mut groups = Vec::new();
    let mut budget = CopyBudget::new(mdf.mmap.len() as u64);
    let mut copied = HashSet::new();
    for data in &mdf.data_groups {
        if data.channel_groups.len() > 1 {
            return Err(MdfError::Unsupported(format!(
                "{operation}: data groups with multiple channel groups (unsorted files) are not supported"
            )));
        }
        for raw in &data.channel_groups {
            let mut stored = data.record_sections(raw, &mdf.mmap)?.copy_cost(&mut copied);
            let signals: HashSet<u64> = raw
                .raw_channels
                .iter()
                .map(|c| &c.block)
                .filter(|c| is_vlsd(c))
                .map(|c| c.data)
                .collect();
            for signal in signals {
                stored = stored.saturating_add(VlsdStream::new(&mdf.mmap, signal)?.copy_cost(&mut copied));
            }
            if !budget.take(stored) {
                return Err(MdfError::Unsupported(format!(
                    "{operation}: the channel groups share more data blocks than can be copied for each"
                )));
            }
            groups.push(Group { file, mdf, data, raw });
        }
    }
    Ok(groups)
}

impl Group<'_> {
    /// Per VLSD channel with offsets of less than 64 bits: how much signal data
    /// they can address, and how much there is.
    pub(crate) fn narrow_signals(&self) -> Result<Vec<(u64, u64)>, MdfError> {
        let channels = self.raw.raw_channels.iter().map(|c| &c.block);
        channels
            .filter(|c| is_vlsd(c) && c.bit_count < 64)
            .map(|c| Ok((1 << c.bit_count, VlsdStream::new(&self.mdf.mmap, c.data)?.len())))
            .collect()
    }
}

pub(crate) fn is_vlsd(channel: &ChannelBlock) -> bool {
    channel.channel_type == 1 && channel.data != 0
}

pub(crate) fn is_virtual(channel: &ChannelBlock) -> bool {
    matches!(channel.channel_type, 3 | 6)
}

/// The record of the output group.
struct RecordLayout {
    id_bytes: usize,
    id: u64,
    /// Data bytes copied from the source.
    data_bytes: usize,
    /// The record index follows the data as a `u64`: the value of the virtual
    /// channels, which would start at 0 again in the output.
    stores_index: bool,
    /// Then the time follows, as `f64` seconds.
    stores_time: bool,
    invalidation_bytes: usize,
}

impl RecordLayout {
    /// Bytes between the copied data bytes and the invalidation bytes.
    fn added_bytes(&self) -> usize {
        8 * (self.stores_index as usize + self.stores_time as usize)
    }
}

/// Which records to copy: those whose master value lies in `start..=end`.
#[derive(Clone, Copy)]
pub(crate) struct TimeWindow {
    pub(crate) start: f64,
    pub(crate) end: f64,
    /// Seconds: does not apply to an angle, distance or index master.
    pub(crate) only_time: bool,
}

/// Copy `groups` into one new channel group, their records one after the
/// other. The groups must have the same channels; the metadata is the first
/// one's. With a `window` only the records whose master value lies in it
/// (bounds included) are copied, or all when there is no master channel.
pub(crate) fn copy_group(
    writer: &mut MdfWriter,
    files: &mut [SourceFile<'_>],
    groups: &[Group<'_>],
    window: Option<TimeWindow>,
) -> Result<(), MdfError> {
    let Some(first) = groups.first() else {
        return Ok(());
    };
    let channels = &first.raw.raw_channels;
    let mut records = Vec::with_capacity(groups.len());
    for group in groups {
        records.push(SourceRecords::new(group, window)?);
    }
    let delays: Vec<u64> = groups.iter().map(|g| files[g.file].later_by).collect();
    let times = CopiedTimes::new(groups, &records, &delays)?;
    let time_channel = times.appended();
    let layout = RecordLayout {
        id_bytes: first.data.block.record_id_len as usize,
        id: first.raw.block.record_id,
        data_bytes: first.raw.block.samples_byte_nr as usize,
        stores_index: (0..channels.len()).any(|i| is_virtual(&channels[i].block) && time_channel != Some(i))
            && (groups.len() > 1 || records[0].master.is_some()),
        stores_time: time_channel.is_some(),
        invalidation_bytes: records[0].invalidation_bytes,
    };

    let file = &mut files[first.file];
    let cg = &first.raw.block;
    let (acq_name_addr, acq_source_addr, comment_addr) = (
        file.copy_block(writer, cg.acq_name_addr)?,
        file.copy_block(writer, cg.acq_source_addr)?,
        file.copy_block(writer, cg.comment_addr)?,
    );
    let cg_id = writer.add_channel_group_with(None, |c| {
        c.acq_name_addr = acq_name_addr;
        c.acq_source_addr = acq_source_addr;
        c.comment_addr = comment_addr;
        c.record_id = cg.record_id;
        // Whether this is a (plain) bus event group.
        c.flags = cg.flags & 0b110;
        c.path_separator = cg.path_separator;
    })?;
    let dg_comment = file.copy_block(writer, first.data.block.comment_addr)?;
    writer.set_data_group_comment(&cg_id, dg_comment)?;
    let mut signals: Vec<SignalCopy> = Vec::new();
    let mut ids = Vec::with_capacity(channels.len());
    let mut previous: Option<String> = None;
    for (i, channel) in channels.iter().enumerate() {
        let source = &channel.block;
        if time_channel == Some(i) {
            let time = ChannelBlock {
                channel_type: 2,
                data_type: DataType::FloatLE,
                byte_offset: (layout.data_bytes + 8 * layout.stores_index as usize) as u32,
                bit_offset: 0,
                bit_count: 64,
                // The value is converted already, but still has its unit.
                conversion_addr: 0,
                unit_addr: source.unit_address(&first.mdf.mmap),
                flags: source.flags
                    & !(CN_FLAG_RANGE_VALID | if is_virtual(source) { CN_FLAGS_INVALIDATION } else { 0 }),
                min_raw_value: 0.0,
                max_raw_value: 0.0,
                ..source.clone()
            };
            let block = file.copy_channel_links(writer, &time)?;
            let cn_id = writer.add_channel_copy(&cg_id, previous.as_deref(), block)?;
            ids.push(cn_id.clone());
            previous = Some(cn_id);
            continue;
        }
        let mut block = file.copy_channel_links(writer, source)?;
        times.shift_value_range(i, 0, &mut block);
        for (g, other) in groups.iter().enumerate().skip(1) {
            let mut other = other.raw.raw_channels[i].block.clone();
            times.shift_value_range(i, g, &mut other);
            join_value_ranges(&mut block, &other);
        }
        if is_virtual(source) && layout.stores_index {
            block.channel_type = if source.channel_type == 3 { 2 } else { 0 };
            block.data_type = DataType::UnsignedIntegerLE;
            block.byte_offset = layout.data_bytes as u32;
            block.bit_offset = 0;
            block.bit_count = 64;
            block.flags &= !CN_FLAGS_INVALIDATION;
        } else if layout.added_bytes() > 0 {
            let bits = block.bit_offset as u64 + block.bit_count as u64;
            if block.byte_offset as u64 + bits.div_ceil(8) > layout.data_bytes as u64 {
                // It lies outside the data bytes, and so not in what is added.
                block.byte_offset = block.byte_offset.saturating_add(layout.added_bytes() as u32);
            }
        }
        let cn_id = writer.add_channel_copy(&cg_id, previous.as_deref(), block)?;
        if is_vlsd(source) {
            // Channels that share their signal data do so in the output.
            let shared = signals.iter_mut().find(|s| {
                groups
                    .iter()
                    .all(|g| g.raw.raw_channels[s.channel].block.data == g.raw.raw_channels[i].block.data)
            });
            match shared {
                Some(signal) => signal.users.push(SignalUser::new(i, cn_id.clone())),
                None => signals.push(SignalCopy {
                    channel: i,
                    users: vec![SignalUser::new(i, cn_id.clone())],
                    out: Vec::new(),
                }),
            }
        }
        ids.push(cn_id.clone());
        previous = Some(cn_id);
    }
    for (channel, id) in channels.iter().zip(&ids) {
        if let Some(size) = size_channel(&channel.block, channels, &first.mdf.mmap) {
            link_data(writer, id, position_of(writer, &ids[size])?)?;
        }
    }

    let data_bytes = u32::try_from(layout.data_bytes + layout.added_bytes())
        .map_err(|_| MdfError::Unsupported("the records are too long to copy".to_string()))?;
    writer.start_data_block_for_cg_raw(
        &cg_id,
        layout.id_bytes as u8,
        data_bytes,
        layout.invalidation_bytes as u32,
    )?;
    let mut pending = Vec::new();
    for (g, (group, records)) in groups.iter().zip(&records).enumerate() {
        if records.sections.record_length() == 0 && layout.data_bytes + layout.added_bytes() > 0 && !records.backed {
            // Every one is written, so a small file could fill the disk.
            let unbacked = &mut files[group.file].unbacked;
            *unbacked = unbacked.checked_sub(records.count).ok_or_else(|| {
                MdfError::InvalidArgument(format!(
                    "refusing to copy {} records of virtual channels: the file stores no data \
                         that confirms this count, and at most {MAX_UNBACKED_RECORDS} are copied without",
                    records.count
                ))
            })?;
        }
        let time = times.of(g);
        copy_records(
            writer,
            &cg_id,
            &layout,
            &mut signals,
            group,
            records,
            time,
            &mut pending,
        )?;
    }
    end_signals(&layout, &mut signals, channels, &mut pending)?;
    writer.write_raw_records(&cg_id, &pending)?;
    writer.finish_data_block(&cg_id)?;
    for signal in signals {
        let address = writer.write_signal_stream(&signal.out)?;
        for SignalUser { id: cn_id, .. } in &signal.users {
            link_data(writer, cn_id, address)?;
        }
    }
    Ok(())
}

fn position_of(writer: &MdfWriter, id: &str) -> Result<u64, MdfError> {
    let position = writer.get_block_position(id);
    position.ok_or_else(|| MdfError::InvalidArgument(format!("block '{id}' not found")))
}

/// Set the `cn_data` link of the written channel `cn_id`.
fn link_data(writer: &mut MdfWriter, cn_id: &str, address: u64) -> Result<(), MdfError> {
    let position = position_of(writer, cn_id)?;
    writer.update_link(position + CN_DATA_LINK, address)
}

/// Which of `channels` holds the number of valid bytes of `channel`, a
/// maximum-length channel (`cn_type` 5).
fn size_channel(channel: &ChannelBlock, channels: &[RawChannel], mmap: &[u8]) -> Option<usize> {
    if channel.channel_type != 5 || channel.data == 0 {
        return None;
    }
    let (_, bytes) = block_at(mmap, channel.data).ok()?;
    let size = ChannelBlock::from_bytes(bytes).ok()?;
    let field = |c: &ChannelBlock| (c.name_addr, c.byte_offset, c.bit_offset, c.bit_count);
    channels.iter().position(|c| field(&c.block) == field(&size))
}

/// Widen the value range `block` states to that of `other`, or drop it when
/// `other` states none.
fn join_value_ranges(block: &mut ChannelBlock, other: &ChannelBlock) {
    if block.flags & other.flags & CN_FLAG_RANGE_VALID != 0 {
        block.min_raw_value = block.min_raw_value.min(other.min_raw_value);
        block.max_raw_value = block.max_raw_value.max(other.max_raw_value);
    } else {
        block.flags &= !CN_FLAG_RANGE_VALID;
        block.min_raw_value = 0.0;
        block.max_raw_value = 0.0;
    }
}

/// The records of a source group and which of them to copy.
struct SourceRecords<'a> {
    sections: RecordSections<'a>,
    invalidation_bytes: usize,
    count: u64,
    /// Whether stored data confirms `count`.
    backed: bool,
    /// The channel that decides which records are copied, and its range.
    master: Option<(PreparedChannel<'a>, f64, f64)>,
}

impl<'a> SourceRecords<'a> {
    fn new(group: &Group<'a>, window: Option<TimeWindow>) -> Result<Self, MdfError> {
        let Group { mdf, data, raw, .. } = *group;
        let sections = data.record_sections(raw, &mdf.mmap)?;
        let (count, backed) = data.records(raw, &mdf.data_groups, &mdf.mmap)?;
        let master = master_channel(&raw.raw_channels).map(|i| &raw.raw_channels[i]);
        // 0 (none) is what old files have instead of 1 (time).
        let master = master.filter(|m| !window.is_some_and(|w| w.only_time) || m.block.sync_type <= 1);
        let master = match (window, master) {
            (Some(TimeWindow { start, end, .. }), Some(master)) => {
                let channel = Channel::in_file(&master.block, data, raw, &mdf.mmap, &mdf.data_groups);
                // Keeps times accumulated like `i * 0.1` inside both bounds.
                let tolerance = |t: f64| t.abs().max(1.0) * 1e-12;
                Some((channel.prepare_times()?, start - tolerance(start), end + tolerance(end)))
            }
            _ => None,
        };
        Ok(SourceRecords {
            invalidation_bytes: data.stored_invalidation_bytes(raw, &mdf.mmap)? as usize,
            sections,
            count,
            backed,
            master,
        })
    }

    /// Call `f` with the records to copy, in order: the bytes of as many as lie
    /// next to each other, and their positions.
    fn for_each_selected(&self, mut f: impl FnMut(&[u8], Range<u64>) -> Result<(), MdfError>) -> Result<(), MdfError> {
        let length = self.sections.record_length();
        let mut times: Vec<f64> = Vec::new();
        // `f` for the selected ones of the records at `positions`.
        let mut select = |run: &[u8], positions: Range<u64>| {
            let Some((master, start, end)) = &self.master else {
                return f(run, positions);
            };
            times.clear();
            let count = positions.end - positions.start;
            master.samples_in(run, positions.start, count, &mut times)?;
            let mut at = 0;
            for group in times.chunk_by(|a, b| in_range(*a, start, end) == in_range(*b, start, end)) {
                let next = at + group.len();
                if in_range(group[0], start, end) {
                    let positions = positions.start + at as u64..positions.start + next as u64;
                    f(&run[at * length..next * length], positions)?;
                }
                at = next;
            }
            Ok(())
        };
        let mut position = 0;
        if length == 0 {
            // Only virtual channels: nothing is stored.
            while position < self.count {
                let next = self.count.min(position + TIMES_AT_ONCE as u64);
                select(&[], position..next)?;
                position = next;
            }
            return Ok(());
        }
        self.sections.for_each_run(0, self.count, |run| {
            // `length` comes from the file: the product must not overflow.
            let records = TIMES_AT_ONCE.min(run.len() / length).max(1);
            run.chunks(records * length).try_for_each(|run| {
                let next = position + (run.len() / length) as u64;
                select(run, position..next)?;
                position = next;
                Ok(())
            })
        })
    }
}

/// Records whose times are decoded together, few enough for the cache.
const TIMES_AT_ONCE: usize = 4096;

fn in_range(time: f64, start: &f64, end: &f64) -> bool {
    time >= *start && time <= *end
}

/// How the times of joined groups are shifted, each by its own delay.
enum CopiedTimes<'a> {
    /// Not at all.
    Kept,
    /// The stored values are changed: the channel's position and field, and
    /// what to add per group.
    Changed(usize, TimeField, Vec<Delta>),
    /// The records get the shifted time in seconds in place of the channel's
    /// value: its position, and per group how to read it and the delay.
    Appended(usize, Vec<(PreparedChannel<'a>, f64)>),
}

/// The same for the records of one group.
#[derive(Clone, Copy)]
enum GroupTimes<'t, 'a> {
    Kept,
    Changed(TimeField, Delta),
    Appended(&'t PreparedChannel<'a>, f64),
}

impl<'a> CopiedTimes<'a> {
    /// For `groups` of one layout and their `records`, with a delay in
    /// nanoseconds for each.
    fn new(groups: &[Group<'a>], records: &[SourceRecords<'a>], delays: &[u64]) -> Result<Self, MdfError> {
        let channels = &groups[0].raw.raw_channels;
        // The time axis, also behind that of an angle, a distance or an index.
        let time = channels.iter().map(|c| &c.block).position(|block| {
            matches!(block.channel_type, 2 | 3) && block.sync_type <= 1 && TimeField::is_number(&block.data_type)
        });
        let Some(time) = time.filter(|_| delays.iter().any(|&d| d != 0)) else {
            return Ok(CopiedTimes::Kept);
        };
        if let Some((field, deltas)) = TimeField::shifts(groups, records, delays, time)? {
            return Ok(CopiedTimes::Changed(time, field, deltas));
        }
        let mut readers = Vec::with_capacity(groups.len());
        for (group, &delay) in groups.iter().zip(delays) {
            let Group { mdf, data, raw, .. } = *group;
            let channel = Channel::in_file(&raw.raw_channels[time].block, data, raw, &mdf.mmap, &mdf.data_groups);
            readers.push((channel.prepare_times()?, delay as f64 / 1e9));
        }
        Ok(CopiedTimes::Appended(time, readers))
    }

    /// The channel whose value is appended.
    fn appended(&self) -> Option<usize> {
        match self {
            CopiedTimes::Appended(channel, _) => Some(*channel),
            _ => None,
        }
    }

    fn of(&self, group: usize) -> GroupTimes<'_, 'a> {
        match self {
            CopiedTimes::Changed(_, field, deltas) if !deltas[group].is_zero() => {
                GroupTimes::Changed(*field, deltas[group])
            }
            CopiedTimes::Appended(_, readers) => GroupTimes::Appended(&readers[group].0, readers[group].1),
            _ => GroupTimes::Kept,
        }
    }

    /// Shift the raw value range of `block`, channel `channel` of `group`.
    fn shift_value_range(&self, channel: usize, group: usize, block: &mut ChannelBlock) {
        if let CopiedTimes::Changed(time, _, deltas) = self
            && *time == channel
            && block.flags & CN_FLAG_RANGE_VALID != 0
        {
            let delta = match deltas[group] {
                Delta::Integer(delta) => delta as f64,
                Delta::Float(delta) => delta,
            };
            block.min_raw_value += delta;
            block.max_raw_value += delta;
        }
    }
}

/// What is added to the stored times of a group.
#[derive(Clone, Copy)]
enum Delta {
    Integer(i128),
    Float(f64),
}

impl Delta {
    fn is_zero(self) -> bool {
        matches!(self, Delta::Integer(0) | Delta::Float(0.0))
    }
}

/// A stored time of whole bytes that no other channel uses.
#[derive(Clone, Copy)]
struct TimeField {
    /// Position in the data bytes, and size.
    at: usize,
    bytes: usize,
    big_endian: bool,
    signed: bool,
}

impl TimeField {
    fn is_number(data_type: &DataType) -> bool {
        use DataType::*;
        matches!(
            data_type,
            UnsignedIntegerLE | UnsignedIntegerBE | SignedIntegerLE | SignedIntegerBE | FloatLE | FloatBE
        )
    }

    /// The field of channel `time` and what to add to it per group so that the
    /// times are later by `delays` nanoseconds. `None` when that is not exact.
    fn shifts(
        groups: &[Group<'_>],
        records: &[SourceRecords<'_>],
        delays: &[u64],
        time: usize,
    ) -> Result<Option<(TimeField, Vec<Delta>)>, MdfError> {
        let channels = &groups[0].raw.raw_channels;
        let block = &channels[time].block;
        let mmap = &groups[0].mdf.mmap[..];
        let factor = match block.load_conversion(mmap)?.as_deref() {
            None => 1.0,
            Some(cc) => match (&cc.cc_type, &cc.cc_val[..]) {
                (ConversionType::Identity, _) => 1.0,
                (ConversionType::Linear, &[_, factor, ..]) => factor,
                _ => return Ok(None),
            },
        };
        let bits = |c: &ChannelBlock| {
            let start = c.byte_offset as u64 * 8 + c.bit_offset as u64;
            start..start + c.bit_count as u64
        };
        let own = bits(block);
        let shared = channels.iter().enumerate().any(|(i, c)| {
            let other = bits(&c.block);
            i != time && !is_virtual(&c.block) && other.start < own.end && own.start < other.end
        });
        let whole = block.bit_offset == 0 && block.bit_count.is_multiple_of(8) && (8..=64).contains(&block.bit_count);
        let stored = groups.iter().all(|g| own.end <= g.raw.block.samples_byte_nr as u64 * 8);
        if is_virtual(block) || !whole || shared || !stored || !factor.is_normal() {
            return Ok(None);
        }
        let field = TimeField {
            at: block.byte_offset as usize,
            bytes: block.bit_count as usize / 8,
            big_endian: matches!(
                block.data_type,
                DataType::UnsignedIntegerBE | DataType::SignedIntegerBE | DataType::FloatBE
            ),
            signed: matches!(block.data_type, DataType::SignedIntegerLE | DataType::SignedIntegerBE),
        };
        let float = matches!(block.data_type, DataType::FloatLE | DataType::FloatBE);
        if float && field.bytes != 8 {
            return Ok(None); // too few digits
        }
        let mut deltas = Vec::with_capacity(groups.len());
        for ((group, records), &delay) in groups.iter().zip(records).zip(delays) {
            let seconds = delay as f64 / 1e9;
            let delta = seconds / factor;
            if float {
                if !delta.is_finite() {
                    return Ok(None);
                }
                deltas.push(Delta::Float(delta));
                continue;
            }
            let Some(ticks) = whole_ticks(delay, factor) else {
                return Ok(None);
            };
            if ticks != 0 && !field.has_room(group, records, ticks)? {
                return Ok(None);
            }
            deltas.push(Delta::Integer(ticks));
        }
        Ok(Some((field, deltas)))
    }

    /// Whether every stored value of `group` can be increased by `ticks`.
    fn has_room(self, group: &Group<'_>, records: &SourceRecords<'_>, ticks: i128) -> Result<bool, MdfError> {
        let bits = 8 * self.bytes as u32;
        let (low, high) = match self.signed {
            true => (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1),
            false => (0, (1i128 << bits) - 1),
        };
        let at = group.data.block.record_id_len as usize + self.at;
        let length = records.sections.record_length();
        let mut room = true;
        records.sections.for_each_run(0, records.count, |run| {
            room = room
                && run
                    .chunks_exact(length)
                    .all(|record| (low..=high).contains(&(self.integer(&record[at..]) + ticks)));
            Ok(())
        })?;
        Ok(room)
    }

    /// The bytes at the start of `field` as little-endian ones.
    fn load(self, field: &[u8]) -> [u8; 8] {
        let mut value = [0; 8];
        value[..self.bytes].copy_from_slice(&field[..self.bytes]);
        if self.big_endian {
            value[..self.bytes].reverse();
        }
        value
    }

    fn integer(self, field: &[u8]) -> i128 {
        let value = u64::from_le_bytes(self.load(field));
        let unused = 64 - 8 * self.bytes as u32;
        match self.signed {
            true => ((value << unused) as i64 >> unused) as i128,
            false => value as i128,
        }
    }

    /// Add `delta` to the value at the start of `field`.
    fn add(self, field: &mut [u8], delta: Delta) {
        let mut value = match delta {
            // `has_room`: the bytes cut off only repeat the sign.
            Delta::Integer(ticks) => ((self.integer(field) + ticks) as u64).to_le_bytes(),
            Delta::Float(delta) => (f64::from_le_bytes(self.load(field)) + delta).to_le_bytes(),
        };
        if self.big_endian {
            value[..self.bytes].reverse();
        }
        field[..self.bytes].copy_from_slice(&value[..self.bytes]);
    }
}

/// `delay` nanoseconds in ticks of `factor` seconds, when that is a whole number.
fn whole_ticks(delay: u64, factor: f64) -> Option<i128> {
    let whole = |ratio: f64| {
        let whole = ratio.round();
        ((1.0..1e18).contains(&whole) && (ratio - whole).abs() <= 1e-12 * whole).then_some(whole as i128)
    };
    let (delay_ns, tick_ns) = (delay as i128, factor.abs() * 1e9);
    let ticks = if let Some(tick_ns) = whole(tick_ns) {
        (delay_ns % tick_ns == 0).then_some(delay_ns / tick_ns)?
    } else if let Some(per_ns) = whole(1.0 / tick_ns) {
        delay_ns.checked_mul(per_ns)?
    } else {
        // 0.1 ns is far below what is stored.
        let (seconds, ticks) = (delay as f64 / 1e9, (delay as f64 / tick_ns).round());
        let exact = (ticks * factor.abs() - seconds).abs() <= 1e-10 + 1e-15 * seconds;
        (exact && ticks < 1e18).then_some(ticks as i128)?
    };
    // More does not fit any field, and must not overflow when added.
    (ticks < 1 << 64).then_some(if factor < 0.0 { -ticks } else { ticks })
}

/// Position of the master channel: the first one, as for the readers.
fn master_channel(channels: &[RawChannel]) -> Option<usize> {
    channels.iter().position(|c| matches!(c.block.channel_type, 2 | 3))
}

/// Append the records of `group` to the open data block of `cg_id`. The last
/// ones stay in `pending`.
fn copy_records(
    writer: &mut MdfWriter,
    cg_id: &str,
    layout: &RecordLayout,
    signals: &mut [SignalCopy],
    group: &Group<'_>,
    records: &SourceRecords<'_>,
    times: GroupTimes<'_, '_>,
    pending: &mut Vec<u8>,
) -> Result<(), MdfError> {
    // The times to append for the records of a run.
    let appended = |run: &[u8], positions: &Range<u64>, out: &mut Vec<f64>| {
        out.clear();
        if let GroupTimes::Appended(reader, delay) = times {
            reader.samples_in(run, positions.start, positions.end - positions.start, out)?;
            out.iter_mut().for_each(|time| *time += delay);
        }
        Ok::<_, MdfError>(())
    };
    let mut seconds: Vec<f64> = Vec::new();
    let length = records.sections.record_length();
    let id_bytes = layout.id_bytes;
    if signals.is_empty() {
        writer.write_raw_records(cg_id, pending)?;
        pending.clear();
    }
    if length == 0 {
        // Only virtual channels: nothing is stored.
        if layout.data_bytes + layout.added_bytes() == 0 {
            return writer.add_empty_records(cg_id, records.count);
        }
        let mut out = Vec::new();
        return records.for_each_selected(|_, positions| {
            appended(&[], &positions, &mut seconds)?;
            out.clear();
            for (i, position) in positions.enumerate() {
                // A group joined with this one may have data bytes.
                out.resize(out.len() + layout.data_bytes, 0);
                if layout.stores_index {
                    out.extend_from_slice(&position.to_le_bytes());
                }
                if layout.stores_time {
                    out.extend_from_slice(&seconds[i].to_le_bytes());
                }
            }
            writer.write_raw_records(cg_id, &out)
        });
    }

    let data_bytes = group.raw.block.samples_byte_nr as usize;
    let same_layout = layout.added_bytes() == 0
        && matches!(times, GroupTimes::Kept)
        && data_bytes == layout.data_bytes
        && (id_bytes == 0 || group.raw.block.record_id == layout.id);
    if same_layout && signals.is_empty() {
        return records.for_each_selected(|run, _| writer.write_raw_records(cg_id, run));
    }

    let mut readers = Vec::with_capacity(signals.len());
    for signal in signals.iter() {
        readers.push(EntryCopier::new(signal.stream(group)?));
    }
    // Data bytes both layouts have; what a shorter source record lacks is 0.
    let shared = data_bytes.min(layout.data_bytes);
    let out = pending;
    let mut copy = |record: &[u8], position: u64, time: Option<&f64>| {
        if out.len() >= 1 << 20 {
            writer.write_raw_records(cg_id, out)?;
            out.clear();
        }
        let start = out.len();
        out.extend_from_slice(&layout.id.to_le_bytes()[..id_bytes.min(8)]);
        out.resize(start + id_bytes, 0);
        out.extend_from_slice(&record[id_bytes..id_bytes + shared]);
        out.resize(start + id_bytes + layout.data_bytes, 0);
        if layout.stores_index {
            out.extend_from_slice(&position.to_le_bytes());
        }
        if let Some(time) = time {
            out.extend_from_slice(&time.to_le_bytes());
        }
        if let GroupTimes::Changed(field, delta) = times {
            field.add(&mut out[start + id_bytes + field.at..], delta);
        }
        out.extend_from_slice(&record[id_bytes + data_bytes..]);
        for (signal, reader) in signals.iter_mut().zip(&mut readers) {
            for user in &mut signal.users {
                let block = &group.raw.raw_channels[user.channel].block;
                let valid = check_value_validity(record, id_bytes, data_bytes as u32, block);
                let offset = match vlsd_offset(block, record, id_bytes) {
                    Ok(offset) => reader.copy(offset, valid, &mut signal.out)?,
                    Err(_) if !valid => continue,
                    Err(e) => return Err(e),
                };
                let field = start + id_bytes + block.byte_offset as usize;
                store_offset(&mut out[field..], block, offset)?;
                user.last = offset;
                user.highest = user.highest.max(offset);
            }
        }
        Ok(())
    };
    records.for_each_selected(|run, positions| {
        appended(run, &positions, &mut seconds)?;
        run.chunks_exact(length)
            .zip(positions)
            .enumerate()
            .try_for_each(|(i, (record, position))| copy(record, position, seconds.get(i)))
    })
}

/// asammdf loads a channel's signal data up to the entry of the last record,
/// so that one must not lie before others: repeat it at the end if it does.
/// `pending` ends with the last record.
fn end_signals(
    layout: &RecordLayout,
    signals: &mut [SignalCopy],
    channels: &[RawChannel],
    pending: &mut [u8],
) -> Result<(), MdfError> {
    let length = layout.id_bytes + layout.data_bytes + layout.added_bytes() + layout.invalidation_bytes;
    let Some(record) = pending.len().checked_sub(length) else {
        return Ok(());
    };
    for signal in signals {
        for user in &signal.users {
            let block = &channels[user.channel].block;
            let end = signal.out.len() as u64;
            if user.last >= user.highest || (block.bit_count < 64 && end >> block.bit_count != 0) {
                continue;
            }
            let from = user.last as usize;
            let (payload, _) = signal.out[from..]
                .split_first_chunk()
                .expect("an entry was copied there");
            let entry = from..from + 4 + u32::from_le_bytes(*payload) as usize;
            signal.out.extend_from_within(entry);
            let field = record + layout.id_bytes + block.byte_offset as usize;
            store_offset(&mut pending[field..], block, end)?;
        }
    }
    Ok(())
}

/// Overwrite the signal data offset of the VLSD channel `block`, whose field
/// starts at `field`.
fn store_offset(field: &mut [u8], block: &ChannelBlock, offset: u64) -> Result<(), MdfError> {
    let (shift, bits) = (block.bit_offset as usize, block.bit_count);
    if bits < 64 && offset >> bits != 0 {
        return Err(MdfError::Unsupported(format!(
            "the copied signal data is too long for the {bits}-bit offsets of its channel"
        )));
    }
    let mask = (u64::MAX >> (64 - bits)) as u128;
    let bytes = (shift + bits as usize).div_ceil(8);
    let Some(field) = field.get_mut(..bytes) else {
        return Err(MdfError::InvalidFile(
            "a variable-length channel lies outside its records".to_string(),
        ));
    };
    let mut value = [0u8; 16];
    value[..bytes].copy_from_slice(field);
    let value = u128::from_le_bytes(value) & !(mask << shift) | (offset as u128) << shift;
    field.copy_from_slice(&value.to_le_bytes()[..bytes]);
    Ok(())
}

/// The signal data of one or more VLSD channels in the output.
struct SignalCopy {
    /// Position of the first channel that uses it.
    channel: usize,
    /// Every channel that does.
    users: Vec<SignalUser>,
    /// `[u32 length][payload]` entries.
    out: Vec<u8>,
}

struct SignalUser {
    /// Position in the group, and id in the output.
    channel: usize,
    id: String,
    /// The offset stored last, and the highest one.
    last: u64,
    highest: u64,
}

impl SignalUser {
    fn new(channel: usize, id: String) -> Self {
        SignalUser {
            channel,
            id,
            last: 0,
            highest: 0,
        }
    }
}

impl SignalCopy {
    fn stream<'a>(&self, group: &Group<'a>) -> Result<VlsdStream<'a>, MdfError> {
        VlsdStream::new(&group.mdf.mmap, group.raw.raw_channels[self.channel].block.data)
    }
}

/// Copies the entries of one signal data stream. One that several records
/// refer to is copied once.
struct EntryCopier<'a> {
    stream: VlsdStream<'a>,
    /// Copied parts of the stream: start, start in the output, length.
    /// Entries copied one after the other make one part.
    parts: BTreeMap<u64, (u64, u64)>,
    /// Start of the part copied last.
    last: u64,
    copied: u64,
    /// Where the output holds an empty entry for invalid records.
    empty: Option<u64>,
}

impl<'a> EntryCopier<'a> {
    fn new(stream: VlsdStream<'a>) -> Self {
        EntryCopier {
            stream,
            parts: BTreeMap::new(),
            last: 0,
            copied: 0,
            empty: None,
        }
    }

    /// The place in `out` of the entry at `offset`, appended unless it is
    /// there. An entry that cannot be read is empty for an invalid record.
    fn copy(&mut self, offset: u64, valid: bool, out: &mut Vec<u8>) -> Result<u64, MdfError> {
        let end = out.len() as u64;
        let payload = match self.stream.entry(offset) {
            Ok(payload) => payload,
            Err(_) if !valid => {
                return Ok(*self.empty.get_or_insert_with(|| {
                    out.extend_from_slice(&[0; 4]);
                    end
                }));
            }
            Err(e) => return Err(e),
        };
        let length = 4 + payload.len() as u64;
        if let Some((start, (to, part))) = self.parts.range(..=offset).next_back()
            && offset + length <= start + part
        {
            return Ok(to + (offset - start));
        }
        self.copied += length;
        if self.copied > self.stream.len() {
            return Err(MdfError::InvalidFile(
                "the entries of a variable-length channel overlap".to_string(),
            ));
        }
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&payload);
        match self.parts.get_mut(&self.last) {
            Some((to, part)) if self.last + *part == offset && *to + *part == end => *part += length,
            _ => {
                self.parts.insert(offset, (end, length));
                self.last = offset;
            }
        }
        Ok(end)
    }
}

/// The blocks copied from a source file.
#[derive(Default)]
struct Copies {
    /// Address in the source to address in the output.
    done: HashMap<u64, u64>,
    /// Their size. Each is copied once, so only overlapping blocks can
    /// exceed the size of the file.
    bytes: u64,
}

impl Copies {
    /// Account for `len` bytes of the source file `mmap`.
    fn count(&mut self, len: usize, mmap: &[u8]) -> Result<(), MdfError> {
        self.bytes = self.bytes.saturating_add(len as u64);
        match self.bytes <= mmap.len() as u64 {
            true => Ok(()),
            false => Err(MdfError::InvalidFile("the metadata blocks overlap".to_string())),
        }
    }
}

/// Recursively copy a referenced block (`##TX`, `##MD`, `##SI`, or `##CC`)
/// from the source MDF mmap into the writer, rewriting any link fields so
/// the new block points at freshly written copies of its dependencies.
///
/// Returns the file offset of the new block, or `Ok(0)` when `src_addr` is
/// `0`, the offset is out of range, or the block type is not one of the
/// handled kinds. Already-cloned source addresses are deduplicated through
/// `cache`.
fn clone_block_to_writer(
    writer: &mut MdfWriter,
    mmap: &[u8],
    src_addr: u64,
    cache: &mut Copies,
) -> Result<u64, MdfError> {
    clone_nested(writer, mmap, src_addr, cache, 0)
}

fn clone_nested(
    writer: &mut MdfWriter,
    mmap: &[u8],
    src_addr: u64,
    cache: &mut Copies,
    depth: usize,
) -> Result<u64, MdfError> {
    if depth > MAX_COPY_DEPTH {
        return Err(MdfError::ConversionChainTooDeep {
            max_depth: MAX_COPY_DEPTH,
        });
    }
    if src_addr == 0 {
        return Ok(0);
    }
    if let Some(&dst) = cache.done.get(&src_addr) {
        return Ok(dst);
    }
    // A link outside the file is dropped (or refused, by a conversion).
    let Ok((header, block)) = block_at(mmap, src_addr) else {
        return Ok(0);
    };
    cache.count(block.len(), mmap)?;

    let dst = match header.id.as_str() {
        "##TX" | "##MD" => {
            // Leaf blocks with no outgoing links: copy raw bytes verbatim.
            writer.write_block(block)?
        }
        "##SI" => {
            let src_block = SourceBlock::from_bytes(block)?;
            // Reserve the cache slot before recursing to break cycles.
            cache.done.insert(src_addr, 0);
            let new_name = clone_nested(writer, mmap, src_block.name_addr, cache, depth + 1)?;
            let new_path = clone_nested(writer, mmap, src_block.path_addr, cache, depth + 1)?;
            let new_comment = clone_nested(writer, mmap, src_block.comment_addr, cache, depth + 1)?;
            // Patch the original block's bytes: `SourceBlock::to_bytes` would
            // drop extra links and data. The link layout is fixed:
            // name/path/comment at offsets 24/32/40 (only the slots actually
            // referenced by `header.links_nr` are touched).
            let mut bytes = block.to_vec();
            let link_count = header.links_nr as usize;
            if link_count >= 1 {
                bytes[24..32].copy_from_slice(&new_name.to_le_bytes());
            }
            if link_count >= 2 {
                bytes[32..40].copy_from_slice(&new_path.to_le_bytes());
            }
            if link_count >= 3 {
                bytes[40..48].copy_from_slice(&new_comment.to_le_bytes());
            }
            writer.write_block(&bytes)?
        }
        "##CC" => {
            let src_block = ConversionBlock::from_bytes(block)?;
            cache.done.insert(src_addr, 0);
            let new_tx_name = clone_nested(writer, mmap, src_block.cc_tx_name.unwrap_or(0), cache, depth + 1)?;
            let new_md_unit = clone_nested(writer, mmap, src_block.cc_md_unit.unwrap_or(0), cache, depth + 1)?;
            let new_md_comment = clone_nested(writer, mmap, src_block.cc_md_comment.unwrap_or(0), cache, depth + 1)?;
            let mut new_refs = Vec::with_capacity(src_block.cc_ref.len());
            for &r in &src_block.cc_ref {
                // 0: `r` is being copied, so it refers to itself.
                if r != 0 && cache.done.get(&r) == Some(&0) {
                    return Err(MdfError::ConversionChainCycle { address: r });
                }
                let copy = clone_nested(writer, mmap, r, cache, depth + 1)?;
                if copy == 0 && r != 0 {
                    return Err(MdfError::broken_reference(src_addr, r));
                }
                new_refs.push(copy);
            }
            let inverse_addr = src_block.cc_cc_inverse.unwrap_or(0);
            let new_cc = ConversionBlock {
                cc_tx_name: (new_tx_name != 0).then_some(new_tx_name),
                cc_md_unit: (new_md_unit != 0).then_some(new_md_unit),
                cc_md_comment: (new_md_comment != 0).then_some(new_md_comment),
                cc_cc_inverse: None,
                cc_ref: new_refs,
                ..src_block
            };
            let copy = writer.write_block(&new_cc.to_bytes()?)?;
            cache.done.insert(src_addr, copy);
            // Last, because the inverse may name this block as its own. No
            // reader follows this link, so a broken one is dropped.
            let inverse = clone_nested(writer, mmap, inverse_addr, cache, depth + 1);
            match inverse {
                Ok(0)
                | Err(
                    MdfError::ConversionChainCycle { .. }
                    | MdfError::ConversionChainTooDeep { .. }
                    | MdfError::BlockLinkError(_),
                ) => {}
                Ok(inverse) => writer.update_link(copy + 48, inverse)?,
                Err(e) => return Err(e),
            }
            copy
        }
        _ => 0,
    };

    if dst != 0 {
        cache.done.insert(src_addr, dst);
    } else {
        // Drop the cycle-breaker placeholder if cloning ultimately failed.
        cache.done.remove(&src_addr);
    }
    Ok(dst)
}

/// What makes two attachments the same (for de-duplicating merged files):
/// their texts, flags, sizes, checksum and the MD5 of the stored payload.
pub(crate) type AttachmentKey = (
    Option<String>,
    Option<String>,
    Option<String>,
    u16,
    u64,
    [u8; 16],
    [u8; 16],
);

/// Copy a source file's `##FH` history chain (with each entry's `##MD`
/// comment) into the writer and put it in front of the writer's own entry,
/// so the output keeps the source's history and adds one line for the
/// operation. A broken or looping chain ends the copy (the entries read
/// before it are kept): history never stops the signals from being copied.
fn copy_file_history_to_writer(
    writer: &mut MdfWriter,
    mmap: &[u8],
    first: u64,
    cache: &mut Copies,
) -> Result<(), MdfError> {
    use crate::blocks::file_history_block::FileHistoryBlock;

    let block_id = |addr: u64| -> Option<&[u8]> {
        let a = usize::try_from(addr).ok()?;
        mmap.get(a..a.checked_add(4)?)
    };
    let mut seen = HashSet::new();
    let (mut out_first, mut out_last) = (0u64, 0u64);
    let mut addr = first;
    while addr != 0 && seen.insert(addr) {
        let Some(bytes) = usize::try_from(addr).ok().and_then(|a| mmap.get(a..)) else {
            break;
        };
        let Ok(block) = FileHistoryBlock::from_bytes(bytes) else {
            break;
        };
        addr = block.next_fh_addr;
        // An entry must carry an ##MD (or plain ##TX) comment; one without a
        // readable comment is skipped rather than copied with a NIL link.
        if !matches!(block_id(block.comment_addr), Some(b"##MD") | Some(b"##TX")) {
            continue;
        }
        let comment = match clone_block_to_writer(writer, mmap, block.comment_addr, cache) {
            Ok(0) | Err(_) => continue,
            Ok(pos) => pos,
        };
        let copy = FileHistoryBlock {
            next_fh_addr: 0,
            comment_addr: comment,
            ..block
        };
        let pos = writer.write_block(&copy.to_bytes()?)?;
        if out_last != 0 {
            writer.update_link(out_last + 24, pos)?;
        } else {
            out_first = pos;
        }
        out_last = pos;
    }
    writer.prepend_file_history(out_first, out_last)
}

/// Copy the `##AT` chain starting at `first` from `mmap` into `writer` —
/// file name, MIME type and comment blocks cloned, the payload copied
/// verbatim (never recompressed). Returns a map from each source `##AT`
/// address to its address in the output, for remapping the channels'
/// attachment links, and the attachments written (for the `reuse` of a later
/// call).
///
/// `reuse` lists attachments already in the output: an identical attachment
/// is mapped to one of them instead of being written again, and each is used
/// at most once — merging two files cut from one recording keeps one copy of
/// each attachment, while a file's own duplicates are all kept. A broken
/// block ends the chain (what was read before it is copied), so a corrupt
/// attachment never stops the signals from being copied. Call while no data
/// block is open.
fn copy_attachments_to_writer(
    writer: &mut MdfWriter,
    mmap: &[u8],
    first: u64,
    cache: &mut Copies,
    reuse: &mut Vec<(AttachmentKey, u64)>,
) -> Result<(HashMap<u64, u64>, Vec<(AttachmentKey, u64)>), MdfError> {
    use crate::blocks::attachment_block::AttachmentBlock;
    use crate::blocks::common::read_string_block;
    use md5::{Digest, Md5};

    struct Source<'m> {
        block: AttachmentBlock,
        payload: &'m [u8],
        key: AttachmentKey,
    }
    let read = |addr: u64, cache: &mut Copies| -> Option<Source<'_>> {
        let bytes = mmap.get(usize::try_from(addr).ok()?..)?;
        let block = AttachmentBlock::from_bytes(bytes).ok()?;
        let payload_start = usize::try_from(block.payload_offset()).ok()?;
        let len = usize::try_from(block.embedded_size).ok()?;
        let payload = bytes.get(payload_start..payload_start.checked_add(len)?)?;
        cache.count(len, mmap).ok()?;
        let key: AttachmentKey = (
            read_string_block(mmap, block.file_name_addr).ok()?,
            read_string_block(mmap, block.mime_type_addr).ok()?,
            read_string_block(mmap, block.comment_addr).ok()?,
            block.flags,
            block.original_size,
            block.md5,
            Md5::digest(payload).into(),
        );
        Some(Source { block, payload, key })
    };

    let mut map = HashMap::new();
    let mut written = Vec::new();
    let mut addr = first;
    while addr != 0 && !map.contains_key(&addr) {
        let Some(Source { block, payload, key }) = read(addr, cache) else {
            break;
        };
        let out = match reuse.iter().position(|(k, _)| *k == key) {
            Some(i) => reuse.swap_remove(i).1,
            None => {
                let copy = AttachmentBlock {
                    file_name_addr: clone_block_to_writer(writer, mmap, block.file_name_addr, cache)?,
                    mime_type_addr: clone_block_to_writer(writer, mmap, block.mime_type_addr, cache)?,
                    comment_addr: clone_block_to_writer(writer, mmap, block.comment_addr, cache)?,
                    ..block.clone()
                };
                let (_, out) = writer.write_attachment_block(&copy, payload)?;
                written.push((key, out));
                out
            }
        };
        map.insert(addr, out);
        addr = block.next_at_addr;
    }
    Ok((map, written))
}
