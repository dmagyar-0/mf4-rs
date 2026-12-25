//! How much memory a file's metadata may take.

use super::channel_array_block::ElementBudget;
use super::channel_block::ChannelBlock;
use crate::error::MdfError;
use std::collections::HashMap;

/// Deepest chain of conversions that is copied into another file; no reader
/// resolves one this deep, and following it could overflow the stack.
pub(crate) const MAX_COPY_DEPTH: usize = 64;

/// Memory a file's shared metadata may take. Channels can refer to the same
/// text or conversion block and each holds a copy of it, so a small file could
/// otherwise fill the memory. Data stored once per use always fits.
pub(crate) struct CopyBudget(u64);

impl CopyBudget {
    /// The budget for a file of `file_size` bytes (0 when unknown).
    pub(crate) fn new(file_size: u64) -> Self {
        CopyBudget(file_size.max(256 << 20))
    }

    /// Take `bytes` out of the budget; `false` once it is spent.
    pub(crate) fn take(&mut self, bytes: u64) -> bool {
        let left = self.0.checked_sub(bytes);
        self.0 = left.unwrap_or(0);
        left.is_some()
    }

    pub(crate) fn is_spent(&self) -> bool {
        self.0 == 0
    }

    /// The budget for what an index or a list of groups holds: texts, block
    /// lists, repeated blocks. Exceeding it fails the call, so it leaves more
    /// room than [`new`](Self::new).
    pub(crate) fn for_metadata(file_size: u64) -> Self {
        CopyBudget(file_size.max(1 << 30))
    }

    /// [`take`](Self::take), an error once the budget is spent.
    pub(crate) fn charge(&mut self, bytes: u64) -> Result<(), MdfError> {
        if self.take(bytes) {
            return Ok(());
        }
        Err(MdfError::Unsupported(
            "the file's channels and groups share more texts or blocks than fit in memory".to_string(),
        ))
    }

    /// Account for texts.
    pub(crate) fn texts<const N: usize>(&mut self, texts: [&Option<String>; N]) -> Result<(), MdfError> {
        self.charge(texts.into_iter().flatten().map(|t| t.len() as u64).sum())
    }
}

/// What walking a file's metadata may use up. One per walk: the in-memory
/// (`mdf_file`) and the range-reader walk (`reader_walk`) take the same from it.
pub(crate) struct WalkLimits {
    pub(crate) elements: ElementBudget,
    /// Conversions loaded while the file is opened.
    pub(crate) conversions: CopyBudget,
    pub(crate) memory: CopyBudget,
    /// Block address to the list it was last seen in.
    visited: HashMap<u64, u32>,
    lists: u32,
}

/// Metadata that is read of any file, whatever size a server claims for it.
const MAX_METADATA: u64 = 64 << 30;

/// Memory a channel or group that is listed again is taken to use.
const REPEATED_BLOCK_BYTES: u64 = 1024;

impl WalkLimits {
    pub(crate) fn new(file_size: u64) -> Self {
        WalkLimits {
            elements: ElementBudget::new(file_size),
            conversions: CopyBudget::new(file_size.min(MAX_METADATA)),
            memory: CopyBudget::for_metadata(file_size.min(MAX_METADATA)),
            visited: HashMap::new(),
            lists: 0,
        }
    }

    /// Start a linked list; its number goes to [`visit`](Self::visit).
    pub(crate) fn start_list(&mut self) -> u32 {
        self.lists += 1;
        self.lists
    }

    /// Record the block at `addr` as part of `list`. A list that comes back to
    /// a block is refused. A block in several lists has several parents, which
    /// is wrong too but readable, so it only takes memory.
    pub(crate) fn visit(&mut self, list: u32, addr: u64, kind: &str) -> Result<(), MdfError> {
        match self.visited.insert(addr, list) {
            None => Ok(()),
            Some(seen) if seen == list => Err(MdfError::BlockLinkError(format!(
                "cycle detected in {kind} linked list at address {addr:#x}"
            ))),
            Some(_) => self.memory.charge(REPEATED_BLOCK_BYTES),
        }
    }

    /// Account for a channel's attachment links, which can overlap other blocks.
    pub(crate) fn channel(&mut self, channel: &ChannelBlock) -> Result<(), MdfError> {
        self.memory.charge(channel.attachment_addrs.len() as u64 * 8)
    }
}
