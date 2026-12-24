use crate::api::channel::{Channel, PreparedChannel};
use crate::api::channel_group::ChannelGroup;
use crate::attachment::IndexedAttachment;
use crate::block_layout::FileLayout;
use crate::blocks::limits::CopyBudget;
use crate::error::MdfError;
use crate::io::{BorrowedSliceReader, ByteRangeReader};
use crate::parallel::{self, Shared};
use crate::parsing::mdf_file::MdfFile;
use crate::signal::Signal;
use crate::types::{
    AttachmentInfo, ChannelInfo, ConversionInfo, GroupInfo, GroupRef, ReadOptions, TimeRange, Window,
    logical_group_members, merge_group_infos, resolve_records, search_time_window,
};
use std::collections::HashMap;
use std::sync::OnceLock;

/// What the channels of one `read_many` share. A time axis is known by the
/// address of its channel block.
struct Batch {
    /// Record windows of a time window, by time axis and the channel's number
    /// of records.
    windows: Shared<(Option<usize>, u64), (u64, u64)>,
    /// Time axes, by the records decoded, `[start, end)`.
    axes: Shared<(usize, u64, u64), Vec<f64>>,
}

/// Names and time-axis links of every physical group, read once on the first
/// lookup — otherwise every lookup re-reads every name block it passes — and
/// indexed so a lookup does not scan every group.
#[derive(Debug)]
struct Lookup {
    /// Per physical group: its (data group, channel group) position in the file.
    locations: Vec<(usize, usize)>,
    /// Per group: its name; `None` when its name block cannot be read (the
    /// lookup that reaches it re-reads it to report the error).
    group_names: Vec<Option<Option<String>>>,
    /// Per group, per channel: its name; `None` when unreadable.
    channel_names: Vec<Vec<Option<Option<String>>>>,
    /// Per group: the group holding its time axis — itself for a local
    /// master, the referenced group for an MDF 4.2 remote master, `None`
    /// when untimed.
    time_groups: Vec<Option<usize>>,
    /// Groups by name, in file order.
    groups_by_name: HashMap<String, Vec<usize>>,
    /// First group whose name cannot be read.
    unreadable_group: Option<usize>,
    /// First `(group, channel)` carrying each (readable) channel name.
    first_channel: HashMap<String, (usize, usize)>,
    /// First `(group, channel)` whose name cannot be read.
    unreadable_channel: Option<(usize, usize)>,
}

impl Lookup {
    fn new(file: &MdfFile) -> Self {
        let mut locations = Vec::new();
        let mut groups = Vec::new();
        for (d, dg) in file.data_groups.iter().enumerate() {
            for (c, cg) in dg.channel_groups.iter().enumerate() {
                locations.push((d, c));
                groups.push(ChannelGroup::with_file_groups(dg, cg, &file.mmap, &file.data_groups));
            }
        }
        let has_master = |g: &ChannelGroup<'_>| {
            g.raw_channel_group()
                .raw_channels
                .iter()
                .any(|c| matches!(c.block.channel_type, 2 | 3))
        };
        let by_addr: HashMap<u64, usize> = groups
            .iter()
            .enumerate()
            .rev()
            .map(|(i, g)| (g.raw_channel_group().addr, i))
            .collect();
        let time_groups = (0..groups.len())
            .map(|i| {
                if has_master(&groups[i]) {
                    return Some(i);
                }
                let target = groups[i].raw_channel_group().block.master_cg_addr;
                if target == 0 {
                    return None;
                }
                by_addr
                    .get(&target)
                    .copied()
                    .filter(|&m| m != i && has_master(&groups[m]))
            })
            .collect();
        let group_names: Vec<Option<Option<String>>> = groups.iter().map(|g| g.name().ok()).collect();
        // Names beyond the budget are treated like unreadable ones: re-read.
        let mut budget = CopyBudget::new(file.mmap.len() as u64);
        let mut name_of = |c: &Channel<'_>| match budget.is_spent() {
            true => None,
            false => c.name().ok().filter(|name| budget.texts([name]).is_ok()),
        };
        let channel_names: Vec<Vec<Option<Option<String>>>> = groups
            .iter()
            .map(|g| g.channels().iter().map(&mut name_of).collect())
            .collect();

        let mut groups_by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (g, name) in group_names.iter().enumerate() {
            if let Some(Some(name)) = name {
                groups_by_name.entry(name.clone()).or_default().push(g);
            }
        }
        let mut first_channel = HashMap::new();
        let mut unreadable_channel = None;
        for (g, names) in channel_names.iter().enumerate() {
            for (c, name) in names.iter().enumerate() {
                match name {
                    Some(Some(name)) => {
                        first_channel.entry(name.clone()).or_insert((g, c));
                    }
                    Some(None) => {}
                    None => {
                        unreadable_channel.get_or_insert((g, c));
                    }
                }
            }
        }
        Lookup {
            locations,
            unreadable_group: group_names.iter().position(Option::is_none),
            group_names,
            channel_names,
            time_groups,
            groups_by_name,
            first_channel,
            unreadable_channel,
        }
    }

    /// Group `g`'s name, when readable.
    fn group_name(&self, g: usize) -> Option<&str> {
        self.group_names[g].as_ref().and_then(|n| n.as_deref())
    }
}

#[derive(Debug)]
/// Reader for a whole MDF 4 file (memory-mapped, or parsed from bytes).
///
/// `Mdf` and [`MdfIndex`](crate::index::MdfIndex) share one reading API —
/// the cross-language contract documented in `docs/API.md`:
///
/// | | |
/// |---|---|
/// | open | [`from_file`](Self::from_file), [`from_bytes`](Self::from_bytes), [`from_url`](Self::from_url) |
/// | metadata | [`groups`](Self::groups), [`group`](Self::group), [`channel`](Self::channel), [`channel_names`](Self::channel_names), [`start_time_ns`](Self::start_time_ns) |
/// | data | [`read`](Self::read) → [`Signal`], [`read_many`](Self::read_many) → `Vec<Signal>`, [`values`](Self::values) → `Vec<f64>` |
/// | inspection | [`time_range`](Self::time_range), [`conversion`](Self::conversion), [`file_layout`](Self::file_layout) |
///
/// Everything is addressed by **name**; a `group` argument narrows a lookup
/// to the group(s) with a name or to the group at a position in
/// [`groups`](Self::groups) (see [`GroupRef`]). Only metadata is parsed up
/// front; samples are decoded when `read` / `values` is called.
///
/// ```no_run
/// use mf4_rs::{Mdf, ReadOptions};
/// # fn main() -> Result<(), mf4_rs::MdfError> {
/// let mdf = Mdf::from_file("recording.mf4")?;
/// for group in mdf.groups()? {
///     println!("{:?}: {} records, {:?}", group.name, group.record_count, group.channel_names);
/// }
/// let speed = mdf.read("Speed", None)?;                 // Signal: values + timestamps
/// let rpm = mdf.values("RPM", &ReadOptions::new().group("Engine").time(Some(1.0), Some(2.0)))?;
/// # Ok(()) }
/// ```
///
/// Rust additionally exposes the borrowed block wrappers behind the contract
/// via [`channel_groups`](Self::channel_groups) ([`ChannelGroup`] /
/// [`Channel`]) for code that needs raw block access.
pub struct Mdf {
    raw: MdfFile,
    /// Group / channel names, filled on the first lookup.
    lookup: OnceLock<Lookup>,
}

impl Mdf {
    /// Open an MDF 4 file from disk (memory-mapped).
    ///
    /// The file must not be modified or truncated while it is in use: an outside
    /// write can change values already handed out, and a truncation can terminate
    /// the process (`SIGBUS`). Replacing the file (writing a new one and renaming
    /// it) is safe. [`from_bytes`](Self::from_bytes) maps nothing.
    ///
    /// Not available on `wasm32-unknown-unknown`; use [`from_bytes`](Self::from_bytes) instead.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_file(path: &str) -> Result<Self, MdfError> {
        let raw = MdfFile::parse_from_file(path)?;
        Ok(Mdf {
            raw,
            lookup: OnceLock::new(),
        })
    }

    /// Parse an MDF 4 file from an owned byte buffer.
    pub fn from_bytes(data: Vec<u8>) -> Result<Self, MdfError> {
        let raw = MdfFile::parse_from_bytes(data)?;
        Ok(Mdf {
            raw,
            lookup: OnceLock::new(),
        })
    }

    /// Download an MDF 4 file in full over HTTP(S) and parse it.
    ///
    /// To read a remote file *without* downloading it, use
    /// [`MdfIndex::from_url`](crate::index::MdfIndex::from_url).
    #[cfg(feature = "http")]
    pub fn from_url(url: &str) -> Result<Self, MdfError> {
        let mut http = crate::io::HttpRangeReader::new(url)?;
        Self::from_bytes(http.fetch_all()?)
    }

    // ----- metadata -------------------------------------------------------

    /// Metadata of every channel group, in file order.
    pub fn groups(&self) -> Result<Vec<GroupInfo>, MdfError> {
        let mut budget = CopyBudget::for_metadata(self.raw.mmap.len() as u64);
        self.channel_groups()
            .iter()
            .map(|g| g.info_within(&mut budget))
            .collect()
    }

    /// Metadata of the first channel group named `name`, or `None`.
    ///
    /// In a column-oriented (MDF 4.2) file one source group is stored as one
    /// group per signal plus a shared time group; this returns them merged
    /// back into the source group (time channel first), so the answer matches
    /// the source file's — also when the time group was shared with another
    /// source group and carries that group's name.
    pub fn group(&self, name: &str) -> Result<Option<GroupInfo>, MdfError> {
        let groups = self.channel_groups();
        let names = self.group_names()?;
        let Some(first) = names.iter().position(|n| *n == Some(name)) else {
            return Ok(None);
        };
        let channel_counts: Vec<usize> = groups
            .iter()
            .map(|g| g.raw_channel_group().raw_channels.len())
            .collect();
        let members = logical_group_members(&names, &self.lookup().time_groups, &channel_counts, first);
        let mut budget = CopyBudget::for_metadata(self.raw.mmap.len() as u64);
        let infos = members
            .iter()
            .map(|&m| groups[m].info_within(&mut budget))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(merge_group_infos(groups[first].info_within(&mut budget)?, infos)))
    }

    /// Metadata of the first channel named `name`, or `None`. Pass `group` to
    /// look only in the group(s) with that name, or in the group at that
    /// position in [`groups`](Self::groups) (see [`GroupRef`]).
    pub fn channel(&self, name: &str, group: impl Into<GroupRef>) -> Result<Option<ChannelInfo>, MdfError> {
        match self.find(name, &group.into())? {
            Some((g, ci)) => Ok(Some(g.channel_at(ci).info()?)),
            None => Ok(None),
        }
    }

    /// Names of every named channel across all groups (duplicates kept).
    pub fn channel_names(&self) -> Result<Vec<String>, MdfError> {
        let mut names = Vec::new();
        let mut budget = CopyBudget::for_metadata(self.raw.mmap.len() as u64);
        for (g, channels) in self.lookup().channel_names.iter().enumerate() {
            for (c, name) in channels.iter().enumerate() {
                let name = match name {
                    Some(name) => name.clone(),
                    None => self.group_at(g).channel_at(c).name()?,
                };
                budget.texts([&name])?;
                names.extend(name);
            }
        }
        Ok(names)
    }

    /// Measurement start time in nanoseconds since the Unix epoch, or `None`
    /// if the file header does not record one.
    pub fn start_time_ns(&self) -> Option<u64> {
        let abs_time = self.raw.header.abs_time;
        if abs_time == 0 { None } else { Some(abs_time) }
    }

    // ----- data -----------------------------------------------------------

    /// Read a channel as a [`Signal`]: its values (conversions applied,
    /// `None` = invalid sample) paired with the group's time axis. For the
    /// master channel itself `timestamps` is empty. With
    /// [`ReadOptions::raw`] the values are the stored ones, unconverted
    /// (the time axis stays physical).
    ///
    /// Errors with [`MdfError::ChannelNotFound`] if no such channel exists.
    ///
    /// `options` is `None` for the whole channel (first match across all
    /// groups), or a [`ReadOptions`] with a group filter and/or a time or
    /// record window:
    ///
    /// ```no_run
    /// # use mf4_rs::{Mdf, ReadOptions};
    /// # fn main() -> Result<(), mf4_rs::MdfError> {
    /// # let mdf = Mdf::from_file("recording.mf4")?;
    /// let speed = mdf.read("Speed", None)?;
    /// let part = mdf.read("Speed", &ReadOptions::new().group("Engine").time(Some(1.0), Some(2.5)))?;
    /// # Ok(()) }
    /// ```
    pub fn read<'o>(&self, name: &str, options: impl Into<Option<&'o ReadOptions>>) -> Result<Signal, MdfError> {
        self.read_impl(name, options.into().unwrap_or(&ReadOptions::default()))
    }

    /// Read several channels at once, with the same `options` for all of
    /// them: one [`Signal`] per name, in the order given.
    ///
    /// Equivalent to calling [`read`](Self::read) for each name, but a time
    /// axis shared by several of the channels is decoded once (in a
    /// column-oriented file every signal of a source group shares one).
    /// Errors with [`MdfError::ChannelNotFound`] — before reading anything —
    /// if any name is unknown.
    pub fn read_many<'o, S: AsRef<str>>(
        &self,
        names: &[S],
        options: impl Into<Option<&'o ReadOptions>>,
    ) -> Result<Vec<Signal>, MdfError> {
        let default = ReadOptions::default();
        let options = options.into().unwrap_or(&default);
        let window = options.window()?;
        let located = names
            .iter()
            .map(|name| self.locate(name.as_ref(), options.group_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        let samples = match window {
            Window::All => Some(located.iter().fold(0u64, |n, (g, _)| {
                n.saturating_add(g.raw_channel_group().block.cycles_nr)
            })),
            Window::Records(_, Some(count)) => Some(count.saturating_mul(located.len() as u64)),
            _ => None,
        };
        let batch = Batch {
            windows: Shared::new(),
            axes: Shared::new(),
        };
        parallel::signals(located.len(), samples, |i| {
            let (g, ci) = &located[i];
            Self::read_located(g, *ci, options.raw, window, Some(&batch))
        })
    }

    fn read_impl(&self, name: &str, options: &ReadOptions) -> Result<Signal, MdfError> {
        let window = options.window()?;
        let (g, ci) = self.locate(name, options.group_ref())?;
        Self::read_located(&g, ci, options.raw, window, None)
    }

    /// Read channel `ci` of `g`: only the records the window selects are
    /// decoded (a time window is searched on the master, not decoded in
    /// full). The channels of a `batch` share their time axis and window.
    fn read_located(
        g: &ChannelGroup<'_>,
        ci: usize,
        raw: bool,
        window: Window,
        batch: Option<&Batch>,
    ) -> Result<Signal, MdfError> {
        let channel = &g.channel_at(ci);
        // First master wins (matches MdfIndex's master selection).
        let master = g.master_channel().filter(|m| !std::ptr::eq(m.block(), channel.block()));
        let prepared = channel.prepare(raw)?;
        let master_prepared = master.as_ref().map(|m| m.prepare(false)).transpose()?;
        let name = channel.name()?.unwrap_or_default();
        let locate = || Self::record_window(channel, &name, &prepared, master_prepared.as_ref(), raw, window);
        let (start, count) = match (batch, &master_prepared) {
            (Some(batch), Some(_)) if matches!(window, Window::Time(..)) => {
                let key = (
                    master.as_ref().map(|m| m.block() as *const _ as usize),
                    prepared.record_count(),
                );
                *batch.windows.get(key, locate)?
            }
            _ => locate()?,
        };
        let values = prepared.samples(start, start + count)?;
        let timestamps = match (&master, &master_prepared) {
            (Some(m), Some(mp)) if mp.record_count() > 0 => {
                // A whole read pairs the values with the whole time axis.
                let (from, to) = match window {
                    Window::All => (0, mp.record_count()),
                    _ => (start, start + count),
                };
                match batch {
                    Some(batch) => {
                        let key = (m.block() as *const _ as usize, from, to);
                        batch.axes.get(key, || mp.samples(from, to))?.to_vec()
                    }
                    None => mp.samples(from, to)?,
                }
            }
            _ => Vec::new(),
        };
        Ok(Signal {
            name,
            unit: channel.unit()?,
            timestamps,
            values,
        })
    }

    /// Records `(start, count)` a window selects in `channel` (prepared as
    /// `prepared`, its group's master as `master`) — the same selection the
    /// index makes: a time window is located by searching the master's time
    /// axis (or the channel's own values when it is the master), probing
    /// single records instead of decoding the axis.
    fn record_window(
        channel: &Channel<'_>,
        name: &str,
        prepared: &PreparedChannel<'_>,
        master: Option<&PreparedChannel<'_>>,
        raw: bool,
        window: Window,
    ) -> Result<(u64, u64), MdfError> {
        let n = prepared.record_count();
        // A (malformed) file may give the master a different record count
        // than the channel; only the records both have can be selected.
        let master = master.filter(|m| m.record_count() > 0);
        let total = master.map_or(n, |m| n.min(m.record_count()));
        match window {
            Window::All => Ok((0, n)),
            Window::Records(start, count) => resolve_records(start, count, total),
            Window::Time(t0, t1) => match master {
                Some(m) => search_time_window(total, t0, t1, |i| m.value_at(i)),
                // The master's own values are its time axis — physical ones,
                // also for a raw read.
                None if channel.is_master() && raw => {
                    let physical = channel.prepare(false)?;
                    search_time_window(n, t0, t1, |i| physical.value_at(i))
                }
                None if channel.is_master() => search_time_window(n, t0, t1, |i| prepared.value_at(i)),
                None if n == 0 => Ok((0, 0)),
                None => Err(MdfError::InvalidArgument(format!(
                    "channel '{name}' has no master (time) channel; cannot select by time"
                ))),
            },
        }
    }

    /// Read a numeric channel as plain `f64` values (no timestamps).
    /// Conversions are applied unless `options.raw`; invalid and non-numeric
    /// samples are `NaN`. `options` as for [`read`](Self::read).
    pub fn values<'o>(&self, name: &str, options: impl Into<Option<&'o ReadOptions>>) -> Result<Vec<f64>, MdfError> {
        let default = ReadOptions::default();
        let options = options.into().unwrap_or(&default);
        let window = options.window()?;
        let (g, ci) = self.locate(name, options.group_ref())?;
        let channel = &g.channel_at(ci);
        let prepared = channel.prepare(options.raw)?;
        if window == Window::All {
            return prepared.samples(0, prepared.record_count());
        }
        let master = g.master_channel().filter(|m| !std::ptr::eq(m.block(), channel.block()));
        let master_prepared = master.as_ref().map(|m| m.prepare(false)).transpose()?;
        let name = channel.name()?.unwrap_or_default();
        let (start, count) =
            Self::record_window(channel, &name, &prepared, master_prepared.as_ref(), options.raw, window)?;
        prepared.samples(start, start + count)
    }

    // ----- inspection -----------------------------------------------------

    /// First and last master (time) value of the group holding `name`, or
    /// `None` for an empty group. Errors if the group has no master channel.
    pub fn time_range(&self, name: &str, group: impl Into<GroupRef>) -> Result<Option<TimeRange>, MdfError> {
        let (g, ci) = self.locate(name, &group.into())?;
        let channel = &g.channel_at(ci);
        // Only the first and last record of the time axis are decoded.
        let axis = match g.master_channel() {
            Some(m) => m.prepare(false)?,
            None if channel.is_master() => channel.prepare(false)?,
            None if channel.prepare(true)?.record_count() == 0 => return Ok(None),
            None => {
                return Err(MdfError::InvalidArgument(format!(
                    "channel '{name}' has no master (time) channel"
                )));
            }
        };
        let n = axis.record_count();
        if n == 0 {
            return Ok(None);
        }
        Ok(Some(TimeRange {
            start: axis.value_at(0)?,
            end: axis.value_at(n - 1)?,
        }))
    }

    /// The conversion `read` / `values` apply to channel `name`, fully
    /// resolved, or `None` when the channel has none.
    pub fn conversion(&self, name: &str, group: impl Into<GroupRef>) -> Result<Option<ConversionInfo>, MdfError> {
        let (g, ci) = self.locate(name, &group.into())?;
        Ok(g.channel_at(ci).conversion()?.as_ref().map(ConversionInfo::from))
    }

    /// The file's attachments (`##AT` blocks), in file order. No attachment
    /// data is read.
    pub fn attachments(&self) -> Result<Vec<AttachmentInfo>, MdfError> {
        Ok(self.attachment_entries()?.into_iter().map(|a| a.info).collect())
    }

    /// The original data of attachment `index` (a position in
    /// [`attachments`](Self::attachments)): decompressed when stored
    /// compressed and checked against its MD5 checksum. Fails with
    /// `InvalidArgument` for an index out of range or an attachment that only
    /// references an external file.
    pub fn attachment_data(&self, index: usize) -> Result<Vec<u8>, MdfError> {
        let entries = self.attachment_entries()?;
        let entry = crate::attachment::embedded(&entries, index)?;
        let mut reader = BorrowedSliceReader {
            data: &self.raw.mmap[..],
        };
        let stored = reader.read_range(entry.data_offset, entry.info.embedded_size)?;
        crate::attachment::decode(&entry.info, stored)
    }

    /// Every attachment with the location of its data.
    pub(crate) fn attachment_entries(&self) -> Result<Vec<IndexedAttachment>, MdfError> {
        let mut reader = BorrowedSliceReader {
            data: &self.raw.mmap[..],
        };
        let file_size = self.raw.mmap.len() as u64;
        crate::attachment::walk(&mut reader, self.raw.header.first_attachment_addr, file_size)
    }

    /// [`attachment_entries`](Self::attachment_entries), keeping what was
    /// read before a broken block (for index builds).
    pub(crate) fn attachment_entries_lenient(&self) -> (Vec<IndexedAttachment>, Option<MdfError>) {
        let mut reader = BorrowedSliceReader {
            data: &self.raw.mmap[..],
        };
        let file_size = self.raw.mmap.len() as u64;
        crate::attachment::walk_lenient(&mut reader, self.raw.header.first_attachment_addr, file_size)
    }

    /// Build a [`FileLayout`] describing every block in this file.
    ///
    /// Useful for debugging or analysing on-disk structure.
    pub fn file_layout(&self) -> Result<FileLayout, MdfError> {
        FileLayout::from_bytes(&self.raw.mmap)
    }

    // ----- Rust-only block access ----------------------------------------

    /// The file's channel groups as borrowed block wrappers.
    ///
    /// This is the layer underneath the contract: each [`ChannelGroup`] /
    /// [`Channel`] references the raw blocks and decodes nothing until asked.
    pub fn channel_groups(&self) -> Vec<ChannelGroup<'_>> {
        let mut groups = Vec::new();

        for raw_data_group in &self.raw.data_groups {
            for raw_channel_group in &raw_data_group.channel_groups {
                groups.push(ChannelGroup::with_file_groups(
                    raw_data_group,
                    raw_channel_group,
                    &self.raw.mmap,
                    &self.raw.data_groups,
                ));
            }
        }

        groups
    }

    /// The first channel named `name` as a borrowed [`Channel`] wrapper. Pass
    /// `group` to look only in the group(s) with that name, or in the group at
    /// that position (see [`GroupRef`]).
    pub fn find_channel(&self, name: &str, group: impl Into<GroupRef>) -> Result<Option<Channel<'_>>, MdfError> {
        Ok(self.find(name, &group.into())?.map(|(g, ci)| g.channel_at(ci)))
    }

    /// First `(group, channel position)` matching `name`. With `group`, every
    /// group carrying that name is searched (a column-oriented file has one
    /// channel group per signal, all sharing the source group's name), then
    /// the time groups they reference under another name — so the shared time
    /// channel is found in every source group it serves, as in the source file.
    /// With a position, that one group is searched, then the time group it
    /// references.
    fn find(&self, name: &str, group: &GroupRef) -> Result<Option<(ChannelGroup<'_>, usize)>, MdfError> {
        let lookup = self.lookup();
        let wanted = match group {
            GroupRef::Name(wanted) => wanted.as_str(),
            GroupRef::Index(g) => {
                let g = *g;
                if g >= lookup.locations.len() {
                    return Ok(None);
                }
                let remote = lookup.time_groups[g].filter(|&t| t != g);
                for g in std::iter::once(g).chain(remote) {
                    if let Some(c) = self.position(g, name)? {
                        return Ok(Some((self.group_at(g), c)));
                    }
                }
                return Ok(None);
            }
            GroupRef::Any => return self.find_any(name),
        };
        if let Some(g) = lookup.unreadable_group {
            self.group_at(g).name()?;
        }
        let named: &[usize] = lookup.groups_by_name.get(wanted).map_or(&[], Vec::as_slice);
        let remote = named
            .iter()
            .filter_map(|&g| lookup.time_groups[g])
            .filter(|&t| lookup.group_name(t) != Some(wanted));
        for g in named.iter().copied().chain(remote) {
            if let Some(c) = self.position(g, name)? {
                return Ok(Some((self.group_at(g), c)));
            }
        }
        Ok(None)
    }

    /// First `(group, channel position)` named `name` in file order — unless
    /// an unreadable name comes first, whose read error a scan in file order
    /// reports.
    fn find_any(&self, name: &str) -> Result<Option<(ChannelGroup<'_>, usize)>, MdfError> {
        let lookup = self.lookup();
        let hit = lookup.first_channel.get(name).copied();
        match (hit, lookup.unreadable_channel) {
            (Some((g, c)), unreadable) if unreadable.is_none_or(|u| (g, c) < u) => Ok(Some((self.group_at(g), c))),
            (None, None) => Ok(None),
            _ => {
                for g in 0..lookup.locations.len() {
                    if let Some(c) = self.position(g, name)? {
                        return Ok(Some((self.group_at(g), c)));
                    }
                }
                Ok(None)
            }
        }
    }

    fn lookup(&self) -> &Lookup {
        self.lookup.get_or_init(|| Lookup::new(&self.raw))
    }

    /// Physical group `g` (in [`channel_groups`](Self::channel_groups) order).
    fn group_at(&self, g: usize) -> ChannelGroup<'_> {
        let (d, c) = self.lookup().locations[g];
        let dg = &self.raw.data_groups[d];
        ChannelGroup::with_file_groups(dg, &dg.channel_groups[c], &self.raw.mmap, &self.raw.data_groups)
    }

    /// Position of the first channel named `name` in group `g`. An
    /// unreadable name it passes is re-read to report its error.
    fn position(&self, g: usize, name: &str) -> Result<Option<usize>, MdfError> {
        for (c, channel_name) in self.lookup().channel_names[g].iter().enumerate() {
            match channel_name {
                Some(n) if n.as_deref() == Some(name) => return Ok(Some(c)),
                Some(_) => {}
                None => {
                    if self.group_at(g).channel_at(c).name()?.as_deref() == Some(name) {
                        return Ok(Some(c));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Every group's name (an unreadable one is re-read to report its error).
    fn group_names(&self) -> Result<Vec<Option<&str>>, MdfError> {
        let lookup = self.lookup();
        let mut names = Vec::with_capacity(lookup.group_names.len());
        for (g, name) in lookup.group_names.iter().enumerate() {
            match name {
                Some(name) => names.push(name.as_deref()),
                None => {
                    self.group_at(g).name()?;
                    return Err(MdfError::BlockSerializationError(format!(
                        "the name of channel group {g} cannot be read"
                    )));
                }
            }
        }
        Ok(names)
    }

    fn locate(&self, name: &str, group: &GroupRef) -> Result<(ChannelGroup<'_>, usize), MdfError> {
        self.find(name, group)?.ok_or_else(|| group.channel_not_found(name))
    }
}
