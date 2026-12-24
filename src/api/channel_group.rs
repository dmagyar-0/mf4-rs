use crate::api::channel::Channel;
use crate::blocks::common::read_string_block;
use crate::blocks::limits::CopyBudget;
use crate::error::MdfError;
use crate::parsing::raw_channel_group::RawChannelGroup;
use crate::parsing::raw_data_group::RawDataGroup;
use crate::parsing::source_info::SourceInfo;
use crate::signal::Signal;

/// High level wrapper for a channel group.
///
/// The struct references raw channel group data and provides ergonomic access
/// to its metadata and channels without decoding any actual samples.
pub struct ChannelGroup<'a> {
    raw_data_group: &'a RawDataGroup,
    raw_channel_group: &'a RawChannelGroup,
    mmap: &'a [u8],
    /// Every data group of the file, used to resolve an MDF 4.2 remote master
    /// (a master channel stored in another channel group). Empty when the
    /// group was built standalone via [`ChannelGroup::new`].
    file_groups: &'a [RawDataGroup],
}

impl std::fmt::Debug for ChannelGroup<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelGroup")
            .field("block", &self.raw_channel_group.block)
            .field("channels", &self.raw_channel_group.raw_channels.len())
            .finish_non_exhaustive()
    }
}

impl<'a> ChannelGroup<'a> {
    /// Create a new [`ChannelGroup`] referencing the underlying raw blocks.
    ///
    /// # Arguments
    /// * `raw_data_group` - Parent data group containing this channel group
    /// * `raw_channel_group` - The raw channel group block
    /// * `mmap` - Memory mapped file backing all data
    ///
    /// # Returns
    /// A [`ChannelGroup`] handle with no decoded data.
    #[doc(hidden)]
    pub fn new(raw_data_group: &'a RawDataGroup, raw_channel_group: &'a RawChannelGroup, mmap: &'a [u8]) -> Self {
        ChannelGroup {
            raw_data_group,
            raw_channel_group,
            mmap,
            file_groups: &[],
        }
    }

    /// Like [`ChannelGroup::new`], but aware of the file's other data groups so
    /// MDF 4.2 remote masters can be resolved.
    pub(crate) fn with_file_groups(
        raw_data_group: &'a RawDataGroup,
        raw_channel_group: &'a RawChannelGroup,
        mmap: &'a [u8],
        file_groups: &'a [RawDataGroup],
    ) -> Self {
        ChannelGroup {
            raw_data_group,
            raw_channel_group,
            mmap,
            file_groups,
        }
    }

    /// The channel holding this group's time axis: the group's own master
    /// channel (channel type 2), or — for an MDF 4.2 column-oriented file —
    /// the master of the channel group referenced by `cg_cg_master`.
    ///
    /// `None` when the group has no master.
    pub fn master_channel(&self) -> Option<Channel<'a>> {
        if let Some(raw) = self
            .raw_channel_group
            .raw_channels
            .iter()
            .find(|c| matches!(c.block.channel_type, 2 | 3))
        {
            return Some(Channel::in_file(
                &raw.block,
                self.raw_data_group,
                self.raw_channel_group,
                self.mmap,
                self.file_groups,
            ));
        }
        let target = self.raw_channel_group.block.master_cg_addr;
        if target == 0 {
            return None;
        }
        for dg in self.file_groups {
            for cg in &dg.channel_groups {
                if cg.addr == target {
                    let raw = cg.raw_channels.iter().find(|c| matches!(c.block.channel_type, 2 | 3))?;
                    return Some(Channel::in_file(&raw.block, dg, cg, self.mmap, self.file_groups));
                }
            }
        }
        None
    }

    /// Retrieve the human readable group name.
    pub fn name(&self) -> Result<Option<String>, MdfError> {
        read_string_block(self.mmap, self.raw_channel_group.block.acq_name_addr)
    }

    /// Retrieve the group comment if present.
    pub fn comment(&self) -> Result<Option<String>, MdfError> {
        read_string_block(self.mmap, self.raw_channel_group.block.comment_addr)
    }

    /// Get the acquisition source information if available.
    pub fn source(&self) -> Result<Option<SourceInfo>, MdfError> {
        let addr = self.raw_channel_group.block.acq_source_addr;
        SourceInfo::from_mmap(self.mmap, addr)
    }

    /// Build all [`Channel`] objects for this group.
    ///
    /// No channel data is decoded; the returned channels simply reference the
    /// raw blocks.
    pub fn channels(&self) -> Vec<Channel<'a>> {
        (0..self.raw_channel_group.raw_channels.len())
            .map(|ci| self.channel_at(ci))
            .collect()
    }

    /// The channel at position `ci`.
    pub(crate) fn channel_at(&self, ci: usize) -> Channel<'a> {
        Channel::in_file(
            &self.raw_channel_group.raw_channels[ci].block,
            self.raw_data_group,
            self.raw_channel_group,
            self.mmap,
            self.file_groups,
        )
    }

    /// Find a channel in this group by name (first match).
    pub fn channel(&self, name: &str) -> Option<Channel<'a>> {
        self.channels()
            .into_iter()
            .find(|c| c.name().ok().flatten().as_deref() == Some(name))
    }

    /// Read a channel of this group by name as a [`Signal`] (values paired
    /// with the group's master/time axis).
    ///
    /// `timestamps` is empty when the group has no master channel or when the
    /// requested channel *is* the master. A remote master (MDF 4.2
    /// column-oriented files) is followed transparently.
    ///
    /// Errors with [`MdfError::ChannelNotFound`] if the group has no such channel.
    pub fn read(&self, name: &str) -> Result<Signal, MdfError> {
        match self.position(name)? {
            Some(ci) => self.read_at(ci),
            None => Err(MdfError::channel_not_found(name, self.name()?.as_deref())),
        }
    }

    /// Index of the first channel named `name` in this group.
    pub(crate) fn position(&self, name: &str) -> Result<Option<usize>, MdfError> {
        for (i, ch) in self.channels().iter().enumerate() {
            if ch.name()?.as_deref() == Some(name) {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }

    /// Read the channel at position `ci` as a [`Signal`].
    pub(crate) fn read_at(&self, ci: usize) -> Result<Signal, MdfError> {
        self.read_at_as(ci, false)
    }

    /// [`read_at`](Self::read_at), with the channel's stored values (no
    /// conversion) when `raw`. The time axis is always physical.
    pub(crate) fn read_at_as(&self, ci: usize, raw: bool) -> Result<Signal, MdfError> {
        let channel = self.channel_at(ci);
        let values = channel.decoded_values_as(raw)?;
        // First master wins (matches MdfIndex's master selection)
        let timestamps = match self.master_channel() {
            Some(m) if !std::ptr::eq(m.block(), channel.block()) => m.values()?,
            _ => Vec::new(),
        };
        Ok(Signal {
            name: channel.name()?.unwrap_or_default(),
            unit: channel.unit()?,
            timestamps,
            values,
        })
    }

    /// This group's metadata as a plain [`GroupInfo`](crate::types::GroupInfo).
    pub fn info(&self) -> Result<crate::types::GroupInfo, MdfError> {
        self.info_within(&mut CopyBudget::for_metadata(self.mmap.len() as u64))
    }

    /// [`info`](Self::info), an error once the channels' texts exceed `budget`.
    pub(crate) fn info_within(&self, budget: &mut CopyBudget) -> Result<crate::types::GroupInfo, MdfError> {
        let mut channels = Vec::new();
        for ch in self.channels() {
            let info = ch.info()?;
            budget.texts([&info.name, &info.unit, &info.comment])?;
            info.source.iter().try_for_each(|s| s.charge(budget))?;
            channels.push(info);
        }
        let (name, comment) = (self.name()?, self.comment()?);
        let source = SourceInfo::lenient(self.mmap, self.raw_channel_group.block.acq_source_addr);
        budget.texts([&name, &comment])?;
        source.iter().try_for_each(|s| s.charge(budget))?;
        Ok(crate::types::GroupInfo {
            name,
            comment,
            record_count: self.raw_channel_group.block.cycles_nr,
            channel_names: channels.iter().filter_map(|c| c.name.clone()).collect(),
            master_channel: match self.master_channel() {
                Some(m) => m.name()?,
                None => None,
            },
            channels,
            source,
        })
    }

    /// Get the raw data group (for internal use)
    #[doc(hidden)]
    pub fn raw_data_group(&self) -> &RawDataGroup {
        self.raw_data_group
    }

    /// Get the raw channel group (for internal use)
    #[doc(hidden)]
    pub fn raw_channel_group(&self) -> &RawChannelGroup {
        self.raw_channel_group
    }

    /// Get the memory mapped data (for internal use)
    pub fn mmap(&self) -> &[u8] {
        self.mmap
    }
}
