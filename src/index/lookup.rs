//! Finding groups and channels, and their metadata.

use super::{IndexedChannel, IndexedChannelGroup, MdfIndex, Source};
use crate::attachment::IndexedAttachment;
use crate::blocks::conversion::ConversionBlock;
use crate::blocks::limits::CopyBudget;
use crate::error::MdfError;
#[cfg(not(target_arch = "wasm32"))]
use crate::io::BorrowedSliceReader;
#[cfg(feature = "http")]
use crate::io::CachingRangeReader;
use crate::types::{
    AttachmentInfo, ChannelInfo, ConversionInfo, GroupInfo, GroupRef, logical_group_members, merge_group_infos,
};
#[cfg(any(feature = "http", not(target_arch = "wasm32")))]
use std::borrow::Cow;

impl MdfIndex {
    pub(super) fn group_and_channel(
        &self,
        g: usize,
        c: usize,
    ) -> Result<(&IndexedChannelGroup, &IndexedChannel), MdfError> {
        let group = self
            .channel_groups
            .get(g)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid group index".to_string()))?;
        let channel = group
            .channels
            .get(c)
            .ok_or_else(|| MdfError::BlockSerializationError("Invalid channel index".to_string()))?;
        Ok((group, channel))
    }

    /// Metadata of every channel group, in file order.
    ///
    /// The raw indexed structures (record layout, data-block locations) are
    /// available through the public [`channel_groups`](Self::channel_groups)
    /// field.
    pub fn groups(&self) -> Result<Vec<GroupInfo>, MdfError> {
        let mut budget = CopyBudget::for_metadata(self.file_size);
        (0..self.channel_groups.len())
            .map(|g| self.group_info(g, &mut budget))
            .collect()
    }

    /// Metadata of the first channel group named `name`, or `None`.
    ///
    /// The groups of a column-oriented (MDF 4.2) file are merged back into
    /// their source group, as [`Mdf::group`](crate::Mdf::group) does.
    pub fn group(&self, name: &str) -> Result<Option<GroupInfo>, MdfError> {
        let names = self.group_names();
        let Some(first) = names.iter().position(|n| n.as_deref() == Some(name)) else {
            return Ok(None);
        };
        let channel_counts: Vec<usize> = self.channel_groups.iter().map(|g| g.channels.len()).collect();
        let members = logical_group_members(&names, &self.time_groups(), &channel_counts, first);
        let mut budget = CopyBudget::for_metadata(self.file_size);
        let infos = members
            .iter()
            .map(|&m| self.group_info(m, &mut budget))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(merge_group_infos(self.group_info(first, &mut budget)?, infos)))
    }

    fn group_names(&self) -> Vec<Option<String>> {
        self.channel_groups.iter().map(|g| g.name.clone()).collect()
    }

    /// For each group, the group holding its time axis: itself for a local
    /// master, the remote master group of an MDF 4.2 column-oriented group,
    /// `None` when untimed.
    fn time_groups(&self) -> Vec<Option<usize>> {
        (0..self.channel_groups.len()).map(|g| self.time_group(g)).collect()
    }

    fn time_group(&self, g: usize) -> Option<usize> {
        let group = self.channel_groups.get(g)?;
        if group.master_channel().is_some() {
            return Some(g);
        }
        group.master_group.filter(|&m| {
            m != g
                && self
                    .channel_groups
                    .get(m)
                    .is_some_and(|mg| mg.master_channel().is_some())
        })
    }

    /// Metadata of the first channel named `name`, or `None`. Pass `group` to
    /// look only in the group(s) with that name, or in the group at that
    /// position in [`groups`](Self::groups) (see [`GroupRef`]).
    pub fn channel(&self, name: &str, group: impl Into<GroupRef>) -> Result<Option<ChannelInfo>, MdfError> {
        Ok(self.indexed_channel(name, group).map(|c| c.info(&self.sources)))
    }

    /// Names of every named channel across all groups (duplicates kept).
    pub fn channel_names(&self) -> Result<Vec<String>, MdfError> {
        Ok(self
            .channel_groups
            .iter()
            .flat_map(|g| g.channels.iter())
            .filter_map(|c| c.name.clone())
            .collect())
    }

    /// Measurement start time in nanoseconds since the Unix epoch, or `None`
    /// if the file header does not record one.
    pub fn start_time_ns(&self) -> Option<u64> {
        self.start_time_ns
    }

    /// Size in bytes of the indexed MDF file.
    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    /// The raw [`IndexedChannel`] of the first channel named `name` (in the
    /// group(s) named `group`, or the group at that position, when given). Rust-only access to the record
    /// layout behind [`channel`](Self::channel).
    pub fn indexed_channel(&self, name: &str, group: impl Into<GroupRef>) -> Option<&IndexedChannel> {
        let (g, c) = self.locate_opt(name, &group.into())?;
        self.channel_groups.get(g)?.channels.get(c)
    }

    fn group_info(&self, g: usize, budget: &mut CopyBudget) -> Result<GroupInfo, MdfError> {
        let group = &self.channel_groups[g];
        // Channels share their sources; the infos hold a copy each.
        let mut charge = |source: Option<usize>| match source.and_then(|i| self.sources.get(i)) {
            Some(source) => source.charge(budget),
            None => Ok(()),
        };
        charge(group.source)?;
        let mut channels = Vec::with_capacity(group.channels.len());
        for channel in &group.channels {
            charge(channel.source)?;
            channels.push(channel.info(&self.sources));
        }
        Ok(GroupInfo {
            name: group.name.clone(),
            comment: group.comment.clone(),
            record_count: group.record_count,
            channel_names: group.channels.iter().filter_map(|c| c.name.clone()).collect(),
            // A column-oriented (MDF 4.2) signal group reports the shared
            // time channel it references.
            master_channel: group
                .master_channel()
                .or_else(|| {
                    group
                        .master_group
                        .and_then(|mg| self.channel_groups.get(mg))
                        .and_then(|mg| mg.master_channel())
                })
                .and_then(|c| c.name.clone()),
            channels,
            source: group.source.and_then(|i| self.sources.get(i)).cloned(),
        })
    }

    /// Position of a channel by name, optionally restricted to a group (by
    /// name or position).
    pub(crate) fn locate_opt(&self, name: &str, group: &GroupRef) -> Option<(usize, usize)> {
        match group {
            GroupRef::Any => self.locate(name),
            GroupRef::Name(group) => self.locate_in(group, name),
            GroupRef::Index(g) => self.locate_at(*g, name),
        }
    }

    /// [`locate_opt`](Self::locate_opt), erroring with `ChannelNotFound`.
    pub(crate) fn locate_checked(&self, name: &str, group: &GroupRef) -> Result<(usize, usize), MdfError> {
        self.locate_opt(name, group)
            .ok_or_else(|| group.channel_not_found(name))
    }

    /// Resolve a channel name in the group at position `g`, then in the time
    /// group it references (MDF 4.2 remote master).
    pub(crate) fn locate_at(&self, g: usize, name: &str) -> Option<(usize, usize)> {
        if g >= self.channel_groups.len() {
            return None;
        }
        let remote = self.time_group(g).filter(|&t| t != g);
        std::iter::once(g).chain(remote).find_map(|g| {
            self.channel_groups[g]
                .channels
                .iter()
                .position(|ch| ch.name.as_deref() == Some(name))
                .map(|c| (g, c))
        })
    }

    /// Resolve a channel name to its `(group_index, channel_index)` position.
    ///
    /// Returns the first match across all groups. Internal helper backing the
    /// name-based public methods.
    pub(crate) fn locate(&self, name: &str) -> Option<(usize, usize)> {
        for (g, group) in self.channel_groups.iter().enumerate() {
            for (c, channel) in group.channels.iter().enumerate() {
                if channel.name.as_deref() == Some(name) {
                    return Some((g, c));
                }
            }
        }
        None
    }

    /// Resolve a `(group name, channel name)` pair to indices.
    ///
    /// Every group carrying that name is searched (a column-oriented file has
    /// one channel group per signal, all named after the source group), then
    /// the time groups they reference under another name — a time axis shared
    /// by several source groups carries only one of their names.
    pub(crate) fn locate_in(&self, group: &str, name: &str) -> Option<(usize, usize)> {
        let named: Vec<usize> = (0..self.channel_groups.len())
            .filter(|&g| self.channel_groups[g].name.as_deref() == Some(group))
            .collect();
        let remote = named
            .iter()
            .filter_map(|&g| self.time_group(g))
            .filter(|&t| self.channel_groups[t].name.as_deref() != Some(group));
        named.iter().copied().chain(remote).find_map(|g| {
            self.channel_groups[g]
                .channels
                .iter()
                .position(|ch| ch.name.as_deref() == Some(name))
                .map(|c| (g, c))
        })
    }

    /// `(group, channel)` of the master (time) channel for the channel at
    /// `(g, c)`: the group's own master, or the remote master of an MDF 4.2
    /// column-oriented group. `None` when there is none or `(g, c)` is itself
    /// the master.
    pub(crate) fn master_location(&self, g: usize, c: usize) -> Option<(usize, usize)> {
        let grp = self.channel_groups.get(g)?;
        if let Some(m) = grp.channels.iter().position(|ch| ch.is_master()) {
            return (m != c).then_some((g, m));
        }
        let mg = grp.master_group?;
        let m = self
            .channel_groups
            .get(mg)?
            .channels
            .iter()
            .position(|ch| ch.is_master())?;
        Some((mg, m))
    }

    /// The data source `read` / `values` fetch sample bytes from, if any.
    pub fn source(&self) -> Option<&Source> {
        self.source.as_ref()
    }

    /// Attach (or replace) the data source used by `read` / `values`.
    ///
    /// Accepts a [`Source`] or a string: `http(s)://` URLs are read with range
    /// requests (with the `http` feature), anything else is a file path.
    ///
    /// A file source is memory-mapped during each read, and must not be
    /// modified or truncated meanwhile: that can return wrong values or
    /// terminate the process (`SIGBUS`). [`open`](Self::open) with a
    /// [`FileRangeReader`](crate::io::FileRangeReader) maps nothing.
    pub fn set_source(&mut self, source: impl Into<Source>) {
        self.source = Some(source.into());
    }

    /// Detach the data source.
    pub fn clear_source(&mut self) {
        self.source = None;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.mapping = Default::default();
        }
    }

    /// The conversion `read` / `values` apply to channel `name`, fully
    /// resolved, or `None` when the channel has none.
    ///
    /// Indexes built over the network record only a conversion's location;
    /// it is then fetched through the attached source on demand.
    pub fn conversion(&self, name: &str, group: impl Into<GroupRef>) -> Result<Option<ConversionInfo>, MdfError> {
        Ok(self.conversion_block(name, group)?.as_ref().map(ConversionInfo::from))
    }

    /// The file's attachments (`##AT` blocks), in file order. Recorded when
    /// the index is built; no data is read.
    pub fn attachments(&self) -> Result<Vec<AttachmentInfo>, MdfError> {
        Ok(self.attachment_entries()?.iter().map(|a| a.info.clone()).collect())
    }

    /// The recorded attachments, or the error that stopped the build's
    /// attachment walk.
    pub(crate) fn attachment_entries(&self) -> Result<&[IndexedAttachment], MdfError> {
        match &self.attachment_error {
            Some(error) => Err(MdfError::BlockSerializationError(error.clone())),
            None => Ok(&self.attachments),
        }
    }

    /// Locate every name (in the group(s) named `group`, when given), failing
    /// with `ChannelNotFound` on the first unknown one.
    pub(crate) fn locate_all<S: AsRef<str>>(
        &self,
        names: &[S],
        group: &GroupRef,
    ) -> Result<Vec<(usize, usize)>, MdfError> {
        names
            .iter()
            .map(|name| self.locate_checked(name.as_ref(), group))
            .collect()
    }

    /// Resolve a channel's conversion, fetching it through the attached source
    /// if it was not resolved at index-build time (the remote / range-reader
    /// path records only its location — see [`IndexedChannel::conversion_addr`]).
    ///
    /// Returns `None` when the channel has no conversion. Errors if resolution
    /// needs the source (a deferred conversion) but none is attached — attach
    /// one with [`set_source`](Self::set_source).
    ///
    /// This returns the raw [`ConversionBlock`]; [`conversion`](Self::conversion)
    /// is the contract method returning a plain [`ConversionInfo`].
    pub fn conversion_block(
        &self,
        name: &str,
        group: impl Into<GroupRef>,
    ) -> Result<Option<ConversionBlock>, MdfError> {
        let (g, c) = self.locate_checked(name, &group.into())?;
        let channel = &self.channel_groups[g].channels[c];
        if let Some(conv) = &channel.conversion {
            return Ok(Some(conv.clone()));
        }
        if channel.conversion_addr == 0 {
            return Ok(None);
        }
        match self.require_source()? {
            #[cfg(not(target_arch = "wasm32"))]
            Source::File(path) => {
                let mmap = self.map_source_file(path)?;
                let mut slice_reader = BorrowedSliceReader { data: &mmap };
                Ok(self
                    .resolve_conversion(channel, &mut slice_reader)?
                    .map(Cow::into_owned))
            }
            #[cfg(target_arch = "wasm32")]
            Source::File(_) => Err(MdfError::BlockSerializationError(
                "file sources are not available on wasm32".to_string(),
            )),
            #[cfg(feature = "http")]
            Source::Url(url) => {
                let http = self.http_source(url)?;
                let mut cached = CachingRangeReader::new(http);
                Ok(self.resolve_conversion(channel, &mut cached)?.map(Cow::into_owned))
            }
        }
    }
}
