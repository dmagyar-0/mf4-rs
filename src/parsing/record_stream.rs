//! Record-level access to sample data held in memory (a memory map or an
//! owned buffer): the fixed-length records of a channel group, and the
//! variable-length (VLSD) signal-data stream of a channel.
//!
//! Both views borrow from the file bytes; nothing is copied except a record
//! that straddles a data-block boundary, which is reassembled in a small
//! buffer, and compressed (`##DZ`) blocks, each inflated once — on first
//! use, so a window only inflates the blocks it touches.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use crate::blocks::common::{BlockHeader, BlockParse, bytes_from, check_stored_lengths, data_body};
use crate::blocks::data_block::DataBlock;
use crate::blocks::data_list_block::DataListBlock;
use crate::blocks::dz_block::{DzBlock, HeaderListBlock, InflatedAhead, MAX_DEFLATE_RATIO};
use crate::error::MdfError;

/// Most records read at once from a group whose count no stored data
/// confirms: a virtual channel stores nothing, so a file of a few hundred
/// bytes can claim any number.
pub(crate) const MAX_UNBACKED_RECORDS: u64 = 1 << 24;

pub(crate) fn unbacked_records_error(count: u64) -> MdfError {
    MdfError::InvalidArgument(format!(
        "refusing to read {count} records of a virtual channel at once: the group stores no data \
         that confirms this count. Read it in record windows of at most {MAX_UNBACKED_RECORDS} records"
    ))
}

/// Whether blocks of `stored` bytes in the file confirm that a group has
/// `records` records. A compressed block's header states its inflated length,
/// which nothing checks until it is inflated; no more than
/// [`MAX_DEFLATE_RATIO`] is possible.
pub(crate) fn confirms_records(records: u64, stored: u64, compressed: bool) -> bool {
    !compressed || records <= stored.saturating_mul(MAX_DEFLATE_RATIO).max(MAX_UNBACKED_RECORDS)
}

/// The data section of one data block: a slice of the file, or a `##DZ`
/// block inflated on first access.
#[derive(Clone)]
pub(crate) enum Section<'a> {
    Plain(DataBlock<'a>),
    Zipped(Arc<Zipped<'a>>),
}

/// A data section handed out by [`Section::data`]: a slice of the file or
/// an inflated `##DZ` block.
#[derive(Clone)]
pub(crate) enum SectionData<'a> {
    File(&'a [u8]),
    Inflated(Arc<[u8]>),
}

impl std::ops::Deref for SectionData<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            SectionData::File(data) => data,
            SectionData::Inflated(data) => data,
        }
    }
}

impl Zipped<'_> {
    fn error(&self, e: &MdfError) -> MdfError {
        e.within(format_args!("compressed data block at offset {:#x}", self.addr))
    }
}

/// A `##DZ` block and, once inflated, its original data section.
pub(crate) struct Zipped<'a> {
    block: DzBlock<'a>,
    addr: u64,
    inflated: OnceLock<Result<Arc<[u8]>, MdfError>>,
}

impl<'a> Section<'a> {
    /// The data block at `addr`: one with an id in `ids` (`"##DT"`, …), or a
    /// `##DZ` block replacing one of them.
    pub(crate) fn at(mmap: &'a [u8], addr: u64, ids: &[&str]) -> Result<Self, MdfError> {
        let bytes = bytes_from(mmap, addr, 24)?;
        let header = BlockHeader::from_bytes(bytes)?;
        if header.id == "##DZ" {
            let block = DzBlock::from_bytes(bytes)?;
            block.info().expect_org(ids)?;
            // Empty sections are skipped, so nothing else would check this.
            if block.org_data_length == 0 {
                block
                    .decompress_shared()
                    .map_err(|e| e.within(format_args!("compressed data block at offset {addr:#x}")))?;
            }
            return Ok(Section::Zipped(Arc::new(Zipped {
                block,
                addr,
                inflated: OnceLock::new(),
            })));
        }
        if !ids.contains(&header.id.as_str()) {
            return Err(MdfError::BlockIDError {
                actual: header.id,
                expected: ids.join(" / "),
            });
        }
        let data = data_body(&header, bytes)?;
        Ok(Section::Plain(DataBlock { header, data }))
    }

    /// Length of the block in the file.
    pub(crate) fn stored_len(&self) -> u64 {
        match self {
            Section::Plain(block) => block.header.block_len,
            Section::Zipped(z) => z.block.header.block_len,
        }
    }

    /// Length of the (original) data section, known without inflating.
    pub(crate) fn len(&self) -> u64 {
        match self {
            Section::Plain(block) => block.data.len() as u64,
            Section::Zipped(z) => z.block.org_data_length,
        }
    }

    /// The data section, inflating a `##DZ` block on first access and
    /// keeping it for the section's lifetime (random access: VLSD entries,
    /// partial reads such as time-window probes).
    pub(crate) fn bytes(&self) -> Result<&[u8], MdfError> {
        match self {
            Section::Plain(block) => Ok(block.data),
            Section::Zipped(z) => match z.inflated.get_or_init(|| z.block.decompress_shared()) {
                Ok(data) => Ok(data),
                Err(e) => Err(z.error(e)),
            },
        }
    }

    /// The data section for a sequential pass: a `##DZ` block is inflated
    /// (or taken from an earlier [`bytes`](Self::bytes) call) but not kept
    /// by the section, so a pass over many compressed blocks holds one
    /// inflated block at a time rather than all of them. With `keep`, the
    /// inflated data is kept as by [`bytes`](Self::bytes).
    pub(crate) fn data(&self, keep: bool) -> Result<SectionData<'a>, MdfError> {
        match self {
            Section::Plain(block) => Ok(SectionData::File(block.data)),
            Section::Zipped(z) => {
                if keep {
                    self.bytes()?;
                }
                match z.inflated.get() {
                    Some(Ok(data)) => Ok(SectionData::Inflated(data.clone())),
                    Some(Err(e)) => Err(z.error(e)),
                    None => z
                        .block
                        .decompress_shared()
                        .map(SectionData::Inflated)
                        .map_err(|e| z.error(&e)),
                }
            }
        }
    }

    /// The `##DZ` block of a section that does not keep its inflated data.
    fn uninflated(&self) -> Option<&Zipped<'a>> {
        match self {
            Section::Zipped(z) if z.inflated.get().is_none() => Some(z),
            _ => None,
        }
    }

    /// The block as a slice of the file, or `None` for a `##DZ` block.
    pub(crate) fn as_block(&self) -> Option<&DataBlock<'a>> {
        match self {
            Section::Plain(block) => Some(block),
            Section::Zipped(_) => None,
        }
    }
}

/// Bytes of records with separate invalidation bytes that are joined at once.
const JOINED_AT_ONCE: usize = 1 << 18;

/// What copying `sections` takes from the budget for a file: their size in the
/// file, which all blocks together cannot exceed, or their inflated size when
/// `copied` has the block already.
fn copy_cost(sections: &[Section<'_>], copied: &mut HashSet<u64>) -> u64 {
    sections.iter().fold(0u64, |cost, section| {
        let address = match section {
            Section::Plain(block) => block.data.as_ptr() as u64,
            Section::Zipped(z) => z.block.data.as_ptr() as u64,
        };
        cost.saturating_add(match copied.insert(address) {
            true => section.stored_len(),
            false => section.len(),
        })
    })
}

/// The data sections of a channel group's data blocks, read as one
/// continuous stream of fixed-size records.
///
/// The blocks of a `##DL` list form one logical byte stream, so a record may
/// start in one block and end in the next (or a later) one; such records are
/// reassembled. A trailing partial record (a truncated recording) is ignored.
pub(crate) struct RecordSections<'a> {
    /// Non-empty data sections, in stream order.
    sections: Vec<Section<'a>>,
    /// Stream offset of each section's first byte.
    starts: Vec<u64>,
    record_size: usize,
    records: u64,
    /// MDF 4.2 `##LD` storage with `##DI` blocks: the invalidation bytes of
    /// each record, stored apart from the data bytes. Every record passed on
    /// is the data bytes followed by these bytes, as in a `##DT` record.
    invalidation: Option<Box<RecordSections<'a>>>,
}

impl<'a> RecordSections<'a> {
    /// View the data sections of `blocks` as records of `record_size` bytes
    /// (record id + data bytes + invalidation bytes). A record size of 0
    /// holds no records.
    pub(crate) fn new(blocks: Vec<Section<'a>>, record_size: usize) -> Self {
        let mut sections = Vec::with_capacity(blocks.len());
        let mut starts = Vec::with_capacity(blocks.len());
        let mut total = 0u64;
        for block in blocks {
            if block.len() == 0 {
                continue;
            }
            starts.push(total);
            total = total.saturating_add(block.len());
            sections.push(block);
        }
        let records = if record_size == 0 {
            0
        } else {
            total / record_size as u64
        };
        RecordSections {
            sections,
            starts,
            record_size,
            records,
            invalidation: None,
        }
    }

    /// Records whose data bytes come from `self` and whose invalidation
    /// bytes come from `invalidation` (`##DV` + `##DI`): each record is
    /// passed on as data bytes followed by invalidation bytes. The record
    /// count is the smaller of the two streams'.
    pub(crate) fn with_invalidation(mut self, invalidation: RecordSections<'a>) -> Self {
        if invalidation.record_size == 0 {
            return self;
        }
        self.records = self.records.min(invalidation.records);
        self.invalidation = Some(Box::new(invalidation));
        self
    }

    /// This stream's own sections, without an invalidation stream.
    fn plain(&self) -> RecordSections<'a> {
        RecordSections {
            sections: self.sections.clone(),
            starts: self.starts.clone(),
            record_size: self.record_size,
            records: self.records,
            invalidation: None,
        }
    }

    /// Number of whole records in the stream.
    pub(crate) fn record_count(&self) -> u64 {
        self.records
    }

    /// Whether the stored blocks confirm that there are `records` records.
    pub(crate) fn confirms(&self, records: u64) -> bool {
        let stored = self.sections.iter().fold(0u64, |n, s| n.saturating_add(s.stored_len()));
        confirms_records(
            records,
            stored,
            self.sections.iter().any(|s| matches!(s, Section::Zipped(_))),
        )
    }

    /// Call `f` with every record of `[start, end)` (clamped to the record
    /// count), in order. Records inside one block are passed as slices of
    /// the file; a record split across blocks is passed reassembled.
    pub(crate) fn for_each(
        &self,
        start: u64,
        end: u64,
        mut f: impl FnMut(&[u8]) -> Result<(), MdfError>,
    ) -> Result<(), MdfError> {
        self.for_each_run(start, end, |run| {
            run.chunks_exact(self.record_length()).try_for_each(&mut f)
        })
    }

    /// Bytes of each record passed on (0 when there are none).
    pub(crate) fn record_length(&self) -> usize {
        self.record_size + self.invalidation.as_ref().map_or(0, |i| i.record_size)
    }

    /// See [`copy_cost`].
    pub(crate) fn copy_cost(&self, copied: &mut HashSet<u64>) -> u64 {
        let own = copy_cost(&self.sections, copied);
        own.saturating_add(self.invalidation.as_ref().map_or(0, |i| i.copy_cost(copied)))
    }

    /// [`for_each`](Self::for_each), but `f` gets as many whole records at
    /// once as lie next to each other, at least one.
    pub(crate) fn for_each_run(
        &self,
        start: u64,
        end: u64,
        mut f: impl FnMut(&[u8]) -> Result<(), MdfError>,
    ) -> Result<(), MdfError> {
        let end = end.min(self.records);
        if start >= end {
            return Ok(());
        }
        if let Some(inval) = &self.invalidation {
            let mut data = RecordCursor::at(self.plain(), start);
            let mut bits = RecordCursor::at(inval.plain(), start);
            let mut joined = Vec::new();
            for i in start..end {
                data.plain_next(|d| joined.extend_from_slice(d)).transpose()?;
                bits.plain_next(|b| joined.extend_from_slice(b)).transpose()?;
                if joined.len() >= JOINED_AT_ONCE || i + 1 == end {
                    f(&joined)?;
                    joined.clear();
                }
            }
            return Ok(());
        }
        let rs = self.record_size;
        let mut pos = start * rs as u64;
        let end_pos = end * rs as u64;
        // Last section starting at or before `pos` (sections are non-empty).
        let mut i = self.starts.partition_point(|&s| s <= pos) - 1;
        let mut carry: Vec<u8> = Vec::new();
        // The section being read. One the read covers whole is not kept
        // inflated (a pass over a large group holds one block at a time);
        // one read in part (a window edge, a single-record probe) is.
        let mut current: Option<(usize, SectionData<'a>)> = None;
        let mut inflated = InflatedAhead::new();
        while pos < end_pos {
            if current.as_ref().is_none_or(|(at, _)| *at != i) {
                let whole = pos == self.starts[i] && end_pos - pos >= self.sections[i].len();
                let data = match (whole, self.sections[i].uninflated()) {
                    (true, Some(z)) => {
                        let following = || {
                            let covered = |&k: &usize| end_pos - self.starts[k] >= self.sections[k].len();
                            (i + 1..self.starts.partition_point(|&s| s < end_pos))
                                .take_while(covered)
                                .map_while(|k| Some(self.sections[k].uninflated()?.block.clone()))
                        };
                        let data = inflated.next(&z.block, following);
                        SectionData::Inflated(data.map_err(|e| z.error(&e))?)
                    }
                    _ => self.sections[i].data(!whole)?,
                };
                current = Some((i, data));
            }
            let section: &[u8] = &current.as_ref().expect("set above").1;
            let offset = (pos - self.starts[i]) as usize;
            let available = section.len() - offset;
            if carry.is_empty() {
                // `pos` is at a record boundary: pass the section's whole
                // records straight through, keep a trailing partial one.
                let wanted = usize::try_from(end_pos - pos).unwrap_or(usize::MAX);
                let span = available.min(wanted);
                let whole = span / rs * rs;
                if whole > 0 {
                    f(&section[offset..offset + whole])?;
                }
                carry.extend_from_slice(&section[offset + whole..offset + span]);
                pos += span as u64;
            } else {
                let take = (rs - carry.len()).min(available);
                carry.extend_from_slice(&section[offset..offset + take]);
                pos += take as u64;
                if carry.len() == rs {
                    f(&carry)?;
                    carry.clear();
                }
            }
            if pos - self.starts[i] == section.len() as u64 {
                i += 1;
            }
        }
        Ok(())
    }
}

/// A lazy cursor over the records of a [`RecordSections`] stream, for
/// iterators that must not collect every record up front. A record split
/// between sections is reassembled in a small reusable buffer, so each record
/// is lent to a closure ([`next_with`](Self::next_with)) rather than returned.
pub(crate) struct RecordCursor<'a> {
    stream: RecordSections<'a>,
    next: u64,
    section: usize,
    buf: Vec<u8>,
    /// Cursor over the separate invalidation bytes (`##DI`), if any.
    invalidation: Option<Box<RecordCursor<'a>>>,
    joined: Vec<u8>,
    /// The section `section` points at, once read (not kept by the section
    /// itself, so a sequential pass holds one inflated block at a time).
    current: Option<(usize, SectionData<'a>)>,
}

impl<'a> RecordCursor<'a> {
    pub(crate) fn new(stream: RecordSections<'a>) -> Self {
        Self::at(stream, 0)
    }

    /// A cursor whose first record is record `start`.
    fn at(mut stream: RecordSections<'a>, start: u64) -> Self {
        let invalidation = stream.invalidation.take().map(|i| Box::new(Self::at(*i, start)));
        let pos = start.saturating_mul(stream.record_size as u64);
        let section = stream.starts.partition_point(|&s| s <= pos).saturating_sub(1);
        RecordCursor {
            stream,
            next: start,
            section,
            buf: Vec::new(),
            invalidation,
            joined: Vec::new(),
            current: None,
        }
    }

    /// `f` applied to the next record, `None` past the last one, or an
    /// error when a compressed block does not inflate.
    pub(crate) fn next_with<T>(&mut self, f: impl FnOnce(&[u8]) -> T) -> Option<Result<T, MdfError>> {
        if let Some(mut inval) = self.invalidation.take() {
            let mut joined = std::mem::take(&mut self.joined);
            joined.clear();
            let found = match self.plain_next(|d| joined.extend_from_slice(d)) {
                Some(Ok(())) => inval.plain_next(|b| joined.extend_from_slice(b)),
                other => other,
            };
            self.invalidation = Some(inval);
            let out = match found {
                Some(Ok(())) => Some(Ok(f(&joined))),
                Some(Err(e)) => Some(Err(e)),
                None => None,
            };
            self.joined = joined;
            return out;
        }
        self.plain_next(f)
    }

    fn plain_next<T>(&mut self, f: impl FnOnce(&[u8]) -> T) -> Option<Result<T, MdfError>> {
        if self.next >= self.stream.records {
            return None;
        }
        let rs = self.stream.record_size;
        let pos = self.next * rs as u64;
        self.next += 1;
        // Sections are non-empty and the record lies within the stream.
        while self.stream.starts[self.section].saturating_add(self.stream.sections[self.section].len()) <= pos {
            self.section += 1;
        }
        if self.current.as_ref().is_none_or(|(at, _)| *at != self.section) {
            match self.stream.sections[self.section].data(false) {
                Ok(data) => self.current = Some((self.section, data)),
                Err(e) => return Some(Err(e)),
            }
        }
        let section: &[u8] = &self.current.as_ref().expect("set above").1;
        let offset = (pos - self.stream.starts[self.section]) as usize;
        if offset + rs <= section.len() {
            return Some(Ok(f(&section[offset..offset + rs])));
        }
        self.buf.clear();
        self.buf.extend_from_slice(&section[offset..]);
        let mut i = self.section + 1;
        while self.buf.len() < rs {
            let next = match self.stream.sections[i].data(false) {
                Ok(next) => next,
                Err(e) => return Some(Err(e)),
            };
            let take = (rs - self.buf.len()).min(next.len());
            self.buf.extend_from_slice(&next[..take]);
            i += 1;
        }
        Some(Ok(f(&self.buf)))
    }
}

/// Reassembles fixed-size records from data sections fed in stream order,
/// for readers that receive the sections one at a time (the index's range
/// reads). A section need not hold whole records: [`feed`](Self::feed)
/// passes on runs of whole records — slices of the section where possible —
/// and keeps the start of a record split between sections until its end
/// arrives.
pub(crate) struct RecordCarry {
    record_size: usize,
    carry: Vec<u8>,
}

impl RecordCarry {
    pub(crate) fn new(record_size: usize) -> Self {
        RecordCarry {
            record_size,
            carry: Vec::new(),
        }
    }

    /// Feed the next section; `f` receives whole records only (each slice a
    /// non-zero multiple of the record size), in order.
    pub(crate) fn feed(
        &mut self,
        mut data: &[u8],
        mut f: impl FnMut(&[u8]) -> Result<(), MdfError>,
    ) -> Result<(), MdfError> {
        let rs = self.record_size;
        if rs == 0 {
            return Ok(());
        }
        if !self.carry.is_empty() {
            let take = (rs - self.carry.len()).min(data.len());
            self.carry.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.carry.len() < rs {
                return Ok(());
            }
            f(&self.carry)?;
            self.carry.clear();
        }
        let whole = data.len() / rs * rs;
        if whole > 0 {
            f(&data[..whole])?;
        }
        self.carry.extend_from_slice(&data[whole..]);
        Ok(())
    }
}

/// A VLSD channel's signal data: the data sections of its `##SD` blocks (one
/// `##SD`, or a `##DL` chain of them) as one virtual stream of
/// `[u32 length][payload]` entries, addressed by the offset each record
/// stores in the channel's fixed-length field.
pub(crate) struct VlsdStream<'a> {
    fragments: Vec<Section<'a>>,
    /// Virtual stream offset of each fragment's first byte.
    starts: Vec<u64>,
    len: u64,
}

impl<'a> VlsdStream<'a> {
    /// Locate the signal data a VLSD channel's `data` link points at.
    pub(crate) fn new(mmap: &'a [u8], data_addr: u64) -> Result<Self, MdfError> {
        let mut stream = VlsdStream {
            fragments: Vec::new(),
            starts: Vec::new(),
            len: 0,
        };
        let mut visited = HashSet::new();
        let mut next = data_addr;
        while next != 0 {
            if !visited.insert(next) {
                return Err(MdfError::BlockLinkError(format!(
                    "cycle detected in VLSD data chain at address {next:#x}"
                )));
            }
            let at = bytes_from(mmap, next, 24)?;
            match BlockHeader::from_bytes(at)?.id.as_str() {
                "##SD" | "##DZ" => {
                    stream.push(Section::at(mmap, next, &["##SD"])?);
                    next = 0;
                }
                "##DL" => {
                    let list = DataListBlock::from_bytes(at)?;
                    for &fragment in &list.data_links {
                        if fragment != 0 {
                            stream.push(Section::at(mmap, fragment, &["##SD"])?);
                        }
                    }
                    next = list.next;
                }
                "##HL" => next = HeaderListBlock::from_bytes(at)?.first_dl,
                other => {
                    return Err(MdfError::BlockIDError {
                        actual: other.to_string(),
                        expected: "##DL, ##HL, ##SD or ##DZ".to_string(),
                    });
                }
            }
        }
        check_stored_lengths(stream.fragments.iter().map(Section::stored_len), mmap.len() as u64)?;
        Ok(stream)
    }

    /// Length of the stream.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// See [`copy_cost`].
    pub(crate) fn copy_cost(&self, copied: &mut HashSet<u64>) -> u64 {
        copy_cost(&self.fragments, copied)
    }

    fn push(&mut self, data: Section<'a>) {
        self.starts.push(self.len);
        self.len = self.len.saturating_add(data.len());
        self.fragments.push(data);
    }

    /// `true` when every fragment is a slice of the file (no `##DZ`).
    pub(crate) fn is_uncompressed(&self) -> bool {
        self.fragments.iter().all(|f| f.as_block().is_some())
    }

    /// [`entry`](Self::entry) as a slice of the file, for a stream without
    /// compressed fragments ([`is_uncompressed`](Self::is_uncompressed)).
    pub(crate) fn entry_in_file(&self, offset: u64) -> Result<&'a [u8], MdfError> {
        let (index, pos) = self.locate(offset)?;
        let Some(block) = self.fragments[index].as_block() else {
            return Err(MdfError::Unsupported(
                "the signal data is compressed (##DZ); read it through Channel / Mdf".to_string(),
            ));
        };
        Self::payload(block.data, offset, index, pos)
    }

    /// Fragment index and position in it of virtual `offset`.
    fn locate(&self, offset: u64) -> Result<(usize, usize), MdfError> {
        if offset >= self.len {
            return Err(MdfError::InvalidFile(format!(
                "VLSD inline offset {offset} is past the end of the {}-byte signal-data stream",
                self.len
            )));
        }
        let index = self.starts.partition_point(|&s| s <= offset) - 1;
        Ok((index, (offset - self.starts[index]) as usize))
    }

    /// The payload of the entry at virtual `offset`. An entry may continue
    /// into the next fragments (asammdf splits the stream at fixed sizes):
    /// it is then reassembled.
    pub(crate) fn entry(&self, offset: u64) -> Result<Cow<'_, [u8]>, MdfError> {
        let (index, pos) = self.locate(offset)?;
        if let Ok(payload) = Self::payload(self.fragments[index].bytes()?, offset, index, pos) {
            return Ok(Cow::Borrowed(payload));
        }
        let prefix = self.read(offset, 4)?;
        let len = u32::from_le_bytes(prefix[..].try_into().unwrap()) as u64;
        if offset + 4 + len > self.len {
            return Err(MdfError::InvalidFile(format!(
                "VLSD entry at virtual offset {offset} declares length {len} which runs past the \
                 end of the {}-byte signal-data stream",
                self.len
            )));
        }
        Ok(Cow::Owned(self.read(offset + 4, len)?))
    }

    /// Bytes `[from, from + len)` of the stream (within its length).
    fn read(&self, from: u64, len: u64) -> Result<Vec<u8>, MdfError> {
        let to = from + len;
        if to > self.len {
            return Err(MdfError::InvalidFile(format!(
                "VLSD entry at virtual offset {from} is truncated: the {}-byte signal-data stream \
                 ends inside it",
                self.len
            )));
        }
        let mut out = Vec::with_capacity(len as usize);
        let mut index = self.starts.partition_point(|&s| s <= from) - 1;
        while (out.len() as u64) < len {
            let fragment = self.fragments[index].bytes()?;
            let at = (from + out.len() as u64 - self.starts[index]) as usize;
            let take = (fragment.len() - at).min((len - out.len() as u64) as usize);
            out.extend_from_slice(&fragment[at..at + take]);
            index += 1;
        }
        Ok(out)
    }

    fn payload(fragment: &[u8], offset: u64, index: usize, pos: usize) -> Result<&[u8], MdfError> {
        let Some(prefix) = fragment.get(pos..pos + 4) else {
            return Err(MdfError::InvalidFile(format!(
                "VLSD entry at virtual offset {offset} is truncated: no room for its length \
                 prefix in fragment {index}"
            )));
        };
        let len = u32::from_le_bytes(prefix.try_into().unwrap()) as usize;
        fragment.get(pos + 4..).and_then(|rest| rest.get(..len)).ok_or_else(|| {
            MdfError::Unsupported(format!(
                "VLSD entry at virtual offset {offset} declares length {len} which exceeds \
                 fragment {index} (size {}); RawChannel::records cannot return an entry split \
                 between fragments as one slice — read it through Channel / Mdf",
                fragment.len()
            ))
        })
    }
}
