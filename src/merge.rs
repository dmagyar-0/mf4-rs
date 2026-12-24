use std::collections::HashMap;

use md5::{Digest, Md5};

use crate::blocks::channel_block::CN_FLAGS_INVALIDATION;
use crate::blocks::common::{BlockParse, DataType, block_at, read_string_block};
use crate::blocks::conversion::ConversionBlock;
use crate::copy::{self, Group, SourceFile, is_vlsd};
use crate::error::MdfError;
use crate::output_file::replace_file;
use crate::parsing::mdf_file::MdfFile;
use crate::writer::MdfWriter;

/// What two channels must have in common for their records to be joined.
#[derive(PartialEq)]
struct ChannelLayout {
    name: Fingerprint,
    unit: Fingerprint,
    data_type: DataType,
    bit_offset: u8,
    byte_offset: u32,
    bit_count: u32,
    channel_type: u8,
    sync_type: u8,
    is_vlsd: bool,
    /// `cn_flags` bits 0 and 1, and the position of the invalidation bit when
    /// there is one.
    invalidation: (u32, u32),
    /// Equal for equivalent conversions: values of different scaling must not
    /// be joined.
    conversion: Fingerprint,
}

/// What two groups must have in common for their records to be joined.
#[derive(PartialEq)]
struct GroupLayout {
    record_id_len: u8,
    invalidation_bytes: u32,
    channels: Vec<ChannelLayout>,
}

/// Fingerprints of a file's texts and conversions: two channels, also of
/// different files, have the same text or an equivalent conversion when they are
/// equal. (Many channels can refer to one long text, so none is copied.)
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
                    // Without the padding.
                    return self.keep(addr, text(read_string_block(self.mmap, addr)?.as_deref()));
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
        self.keep(addr, digest.finalize().into())
    }

    fn keep(&mut self, addr: u64, fingerprint: Fingerprint) -> Result<Fingerprint, MdfError> {
        self.known.insert(addr, Some(fingerprint));
        Ok(fingerprint)
    }
}

/// The fingerprint of a `##TX` or `##MD` block with these contents.
fn text(contents: Option<&str>) -> Fingerprint {
    let mut digest = Md5::new();
    digest.update(b"T");
    digest.update(contents.unwrap_or_default());
    digest.finalize().into()
}

/// A group and what decides which others it can be joined with.
struct Candidate<'a> {
    group: Group<'a>,
    name: Fingerprint,
    layout: GroupLayout,
    /// [`Group::narrow_signals`] of all groups joined.
    narrow_signals: Vec<(u64, u64)>,
}

impl Candidate<'_> {
    /// Whether the records of `other` can follow those of this group.
    fn joins(&self, other: &Candidate<'_>) -> bool {
        let mut signals = self.narrow_signals.iter().zip(&other.narrow_signals);
        self.layout == other.layout && signals.all(|((limit, own), (_, other))| own + other <= *limit)
    }
}

/// A group of the output and the source groups to join in it.
type Joined<'a> = (Candidate<'a>, Vec<Group<'a>>);

fn join<'a>(target: &mut Joined<'a>, candidate: Candidate<'a>) {
    for (own, other) in target.0.narrow_signals.iter_mut().zip(&candidate.narrow_signals) {
        own.1 += other.1;
    }
    target.1.push(candidate.group);
}

fn candidates<'a>(mdf: &'a MdfFile, file: usize) -> Result<Vec<Candidate<'a>>, MdfError> {
    let mmap = &mdf.mmap[..];
    let mut fingerprints = Fingerprints::new(mmap);
    let mut candidates = Vec::new();
    for group in copy::groups(mdf, file, "merge")? {
        let mut channels = Vec::with_capacity(group.raw.raw_channels.len());
        for channel in &group.raw.raw_channels {
            let block = &channel.block;
            let flags = block.flags & CN_FLAGS_INVALIDATION;
            channels.push(ChannelLayout {
                name: match &block.name {
                    // An array element's own name (`Name[i]`).
                    Some(name) => text(Some(name)),
                    None => fingerprints.of(block.name_addr, 0)?,
                },
                unit: fingerprints.of(block.unit_addr, 0)?,
                data_type: block.data_type.clone(),
                bit_offset: block.bit_offset,
                byte_offset: block.byte_offset,
                bit_count: block.bit_count,
                channel_type: block.channel_type,
                sync_type: block.sync_type,
                is_vlsd: is_vlsd(block),
                invalidation: (
                    flags,
                    if flags & 0b10 != 0 {
                        block.pos_invalidation_bit
                    } else {
                        0
                    },
                ),
                conversion: fingerprints.of(block.conversion_addr, 0)?,
            });
        }
        candidates.push(Candidate {
            name: fingerprints.of(group.raw.block.acq_name_addr, 0)?,
            layout: GroupLayout {
                record_id_len: group.data.block.record_id_len,
                invalidation_bytes: group.data.stored_invalidation_bytes(group.raw, mmap)?,
                channels,
            },
            narrow_signals: group.narrow_signals()?,
            group,
        });
    }
    Ok(candidates)
}

/// Merge two MDF files into a new file.
///
/// Channel groups that share the same layout — channel names, data types,
/// offsets, bit counts, channel/sync types, invalidation bits, **units and
/// conversions** — are concatenated; groups that do not match are appended as
/// separate groups. Groups of the same name are joined before others. Channel
/// groups whose signal data would be too long for the offsets of a
/// variable-length channel stay separate, and so does a group whose virtual
/// channels an earlier merge has stored. Records are copied as they are stored, and so are the
/// channels' and groups' other properties; a merged group has those of `first`.
///
/// Master/time channel values are concatenated verbatim (no re-basing of the
/// second file's time axis); the output's header start time is taken from
/// `first`.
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

    let mut merged: Vec<Joined<'_>> = Vec::new();
    for candidate in candidates(&mdf1, 0)? {
        let groups = vec![candidate.group];
        merged.push((candidate, groups));
    }
    // First the groups with a namesake that is not joined yet, so that none of
    // the others takes it.
    let mut others = Vec::new();
    for candidate in candidates(&mdf2, 1)? {
        let namesake = merged
            .iter_mut()
            .find(|(own, groups)| groups.len() == 1 && own.name == candidate.name && own.joins(&candidate));
        match namesake {
            Some(target) => join(target, candidate),
            None => others.push(candidate),
        }
    }
    for candidate in others {
        let best = merged
            .iter_mut()
            .filter(|(own, _)| own.joins(&candidate))
            .min_by_key(|(own, groups)| (own.name != candidate.name, groups.len()));
        match best {
            Some(target) => join(target, candidate),
            None => {
                let groups = vec![candidate.group];
                merged.push((candidate, groups));
            }
        }
    }

    let mut writer = MdfWriter::from_file(output);
    writer.init_mdf_file_with_history("merged from two files")?;
    // The output takes the first file's header, so also its history.
    copy::copy_start_time(&mut writer, &mdf1)?;
    let mut files = [SourceFile::new(&mdf1), SourceFile::new(&mdf2)];
    files[0].copy_history(&mut writer)?;
    // An attachment of the second file that the first has too is written once.
    let mut written = files[0].copy_attachments(&mut writer, &mut Vec::new())?;
    files[1].copy_attachments(&mut writer, &mut written)?;
    for (_, groups) in &merged {
        copy::copy_group(&mut writer, &mut files, groups, None)?;
    }
    writer.finalize()
}
