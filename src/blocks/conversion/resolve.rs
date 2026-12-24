//! Resolving a conversion's references (`cc_ref`) into the block itself, so
//! that it can be applied without the file.
//!
//! The file is untrusted: links may form cycles, point outside the file, or
//! expand a few shared blocks into a huge tree. Every resolution goes through
//! [`Resolver`], which bounds depth and size, whether the bytes come from a
//! slice or from a [`ByteRangeReader`].

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use super::base::ConversionBlock;
use super::types::ConversionType;
use crate::blocks::common::{
    read_string_block, read_string_block_via_reader, slice_at, too_short, BlockHeader, BlockParse,
};
use crate::error::MdfError;
use crate::index::ByteRangeReader;

/// Deepest chain of nested conversions.
const MAX_DEPTH: usize = 20;
/// Bytes one conversion may resolve in total. Its reference count is a 16-bit
/// number, so real conversions stay far below.
const MAX_TOTAL: u64 = 64 << 20;
/// Bytes one conversion may resolve by expanding blocks it already resolved.
/// Writers share text blocks between references, so some repetition is normal;
/// nested conversions that share references grow exponentially with it.
const MAX_REPEATED: u64 = 16 << 20;
/// What a resolved text or conversion costs in memory beyond its block's own
/// bytes (map entry, strings, vectors).
const NODE_COST: u64 = 256;

/// Where referenced blocks are read from.
trait BlockSource {
    /// Bytes `[addr, addr + len)` of the file; [`MdfError::TooShortBuffer`]
    /// when it ends before that.
    fn read(&mut self, addr: u64, len: u64) -> Result<Cow<'_, [u8]>, MdfError>;
    /// The text of the `##TX` / `##MD` block at `addr`.
    fn text(&mut self, addr: u64) -> Result<Option<String>, MdfError>;
}

struct SliceSource<'a>(&'a [u8]);

impl BlockSource for SliceSource<'_> {
    fn read(&mut self, addr: u64, len: u64) -> Result<Cow<'_, [u8]>, MdfError> {
        slice_at(self.0, addr, len).map(Cow::Borrowed)
    }

    fn text(&mut self, addr: u64) -> Result<Option<String>, MdfError> {
        read_string_block(self.0, addr)
    }
}

struct ReaderSource<'r, R> {
    reader: &'r mut R,
    /// Nothing at or past this address is requested: a remote source refuses
    /// such a range outright, and a probing reader would ask for it forever.
    file_size: u64,
}

impl<R> ReaderSource<'_, R> {
    fn check(&self, addr: u64, len: u64) -> Result<(), MdfError> {
        match addr.checked_add(len) {
            Some(end) if end <= self.file_size => Ok(()),
            _ => Err(too_short(usize::try_from(self.file_size).unwrap_or(usize::MAX), addr.saturating_add(len))),
        }
    }
}

impl<R: ByteRangeReader<Error = MdfError>> BlockSource for ReaderSource<'_, R> {
    fn read(&mut self, addr: u64, len: u64) -> Result<Cow<'_, [u8]>, MdfError> {
        self.check(addr, len)?;
        self.reader.read_range(addr, len).map(Cow::Owned)
    }

    fn text(&mut self, addr: u64) -> Result<Option<String>, MdfError> {
        if addr != 0 {
            self.check(addr, 24)?;
        }
        read_string_block_via_reader(self.reader, addr)
    }
}

struct Resolver<S> {
    source: S,
    /// Conversions being resolved, from the outermost to the current one: a
    /// link to one of them is a cycle.
    path: Vec<u64>,
    /// Blocks resolved so far, to tell a first visit from a repetition.
    seen: HashSet<u64>,
    total: u64,
    repeated: u64,
}

impl<S: BlockSource> Resolver<S> {
    fn new(source: S) -> Self {
        Resolver { source, path: Vec::new(), seen: HashSet::new(), total: 0, repeated: 0 }
    }

    /// Account for `bytes` resolved from the block at `addr`.
    fn charge(&mut self, addr: u64, bytes: u64) -> Result<(), MdfError> {
        let cost = bytes.saturating_add(NODE_COST);
        self.total = self.total.saturating_add(cost);
        if !self.seen.insert(addr) {
            self.repeated = self.repeated.saturating_add(cost);
        }
        if self.total > MAX_TOTAL || self.repeated > MAX_REPEATED {
            return Err(MdfError::BlockSerializationError(format!(
                "conversion refers to too much data to resolve (over {} MiB, {} MiB of it repeated)",
                self.total >> 20,
                self.repeated >> 20
            )));
        }
        Ok(())
    }

    fn formula(&mut self, conversion: &mut ConversionBlock) -> Result<(), MdfError> {
        if conversion.cc_type == ConversionType::Algebraic
            && let Some(&addr) = conversion.cc_ref.first()
            && let Some(formula) = self.source.text(addr)?
        {
            conversion.formula = Some(formula);
        }
        Ok(())
    }

    fn resolve(&mut self, conversion: &mut ConversionBlock, address: u64) -> Result<(), MdfError> {
        if self.path.len() > MAX_DEPTH {
            return Err(MdfError::ConversionChainTooDeep { max_depth: MAX_DEPTH });
        }
        self.path.push(address);
        self.formula(conversion)?;

        // The last reference of a range-to-text conversion is its default;
        // with two references or fewer it is not told apart from the others.
        let default_ref = (conversion.cc_type == ConversionType::RangeToText && conversion.cc_ref.len() > 2)
            .then(|| conversion.cc_ref.len() - 1);
        let mut texts = HashMap::new();
        let mut conversions = HashMap::new();
        for (i, &link) in conversion.cc_ref.iter().enumerate() {
            if link == 0 {
                continue;
            }
            if self.path.contains(&link) {
                return Err(MdfError::ConversionChainCycle { address: link });
            }
            let header = match self.source.read(link, 24) {
                Ok(bytes) => BlockHeader::from_bytes(&bytes)?,
                // A link outside the file is skipped, like a NIL link.
                Err(MdfError::TooShortBuffer { .. }) => continue,
                Err(e) => return Err(e),
            };
            match header.id.as_str() {
                "##TX" => {
                    if let Some(text) = self.source.text(link)? {
                        self.charge(link, text.len() as u64)?;
                        texts.insert(i, text);
                    }
                }
                "##CC" => {
                    self.charge(link, header.block_len)?;
                    let mut nested = ConversionBlock::from_bytes(&self.source.read(link, header.block_len)?)?;
                    self.resolve(&mut nested, link)?;
                    // A bitfield's part is shown as "name = value"; keep the
                    // name so that applying it needs no file access.
                    if conversion.cc_type == ConversionType::BitfieldText
                        && let Some(name_addr) = nested.cc_tx_name
                    {
                        match self.source.text(name_addr) {
                            Ok(Some(name)) => {
                                self.charge(name_addr, name.len() as u64)?;
                                texts.insert(i, name);
                            }
                            Ok(None) | Err(MdfError::TooShortBuffer { .. }) => {}
                            Err(e) => return Err(e),
                        }
                    }
                    if Some(i) == default_ref {
                        conversion.default_conversion = Some(Box::new(nested));
                    } else {
                        conversions.insert(i, Box::new(nested));
                    }
                }
                _ => {}
            }
        }
        if !texts.is_empty() {
            conversion.resolved_texts = Some(texts);
        }
        if !conversions.is_empty() {
            conversion.resolved_conversions = Some(conversions);
        }
        self.path.pop();
        Ok(())
    }
}

impl ConversionBlock {
    /// Resolve all dependencies for this conversion block to make it self-contained.
    /// This reads referenced text blocks and nested conversions from the file data
    /// and stores them in the resolved_texts and resolved_conversions fields.
    ///
    /// Supports nested conversions with cycle detection and a limit on depth
    /// and total size.
    ///
    /// # Arguments
    /// * `file_data` - Memory mapped MDF bytes used to read referenced data
    ///
    /// # Returns
    /// `Ok(())` on success or an [`MdfError`] if resolution fails
    pub fn resolve_all_dependencies(&mut self, file_data: &[u8]) -> Result<(), MdfError> {
        self.resolve_all_dependencies_with_address(file_data, 0)
    }

    /// [`resolve_all_dependencies`](Self::resolve_all_dependencies) for the
    /// block at `current_address`, which a reference back to it then reports
    /// as a cycle.
    pub fn resolve_all_dependencies_with_address(
        &mut self,
        file_data: &[u8],
        current_address: u64,
    ) -> Result<(), MdfError> {
        self.resolve_counted(file_data, current_address).map(|_| ())
    }

    /// [`resolve_all_dependencies_with_address`](Self::resolve_all_dependencies_with_address),
    /// returning the approximate memory the resolved data takes.
    pub(crate) fn resolve_counted(&mut self, file_data: &[u8], address: u64) -> Result<u64, MdfError> {
        let mut resolver = Resolver::new(SliceSource(file_data));
        resolver.resolve(self, address)?;
        Ok(resolver.total)
    }

    /// [`resolve_all_dependencies_with_address`](Self::resolve_all_dependencies_with_address)
    /// through a [`ByteRangeReader`], e.g. over HTTP range requests.
    pub fn resolve_all_dependencies_via_reader<R>(
        &mut self,
        reader: &mut R,
        current_address: u64,
    ) -> Result<(), MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        self.resolve_via_reader_within(reader, current_address, u64::MAX)
    }

    /// [`resolve_all_dependencies_via_reader`](Self::resolve_all_dependencies_via_reader)
    /// for a file of `file_size` bytes (0 when unknown): links past its end
    /// are not requested.
    pub(crate) fn resolve_via_reader_within<R>(
        &mut self,
        reader: &mut R,
        current_address: u64,
        file_size: u64,
    ) -> Result<(), MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        let file_size = if file_size == 0 { u64::MAX } else { file_size };
        Resolver::new(ReaderSource { reader, file_size }).resolve(self, current_address)
    }

    /// Resolve and store the algebraic formula referenced by this block.
    ///
    /// # Arguments
    /// * `file_data` - Memory mapped MDF bytes used to read the formula text.
    ///
    /// # Returns
    /// `Ok(())` on success or an [`MdfError`] if the formula block cannot be
    /// read.
    pub fn resolve_formula(&mut self, file_data: &[u8]) -> Result<(), MdfError> {
        Resolver::new(SliceSource(file_data)).formula(self)
    }

    /// Resolve the algebraic formula via a [`ByteRangeReader`].
    pub fn resolve_formula_via_reader<R>(&mut self, reader: &mut R) -> Result<(), MdfError>
    where
        R: ByteRangeReader<Error = MdfError>,
    {
        Resolver::new(ReaderSource { reader, file_size: u64::MAX }).formula(self)
    }
}
