//! File attachments (`##AT` blocks): the walk shared by `Mdf` and
//! `MdfIndex`, and the decoding / encoding of embedded data.

use crate::blocks::limits::CopyBudget;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

use md5::{Digest, Md5};

use crate::blocks::attachment_block::{AT_FLAG_COMPRESSED, AT_FLAG_EMBEDDED, AT_FLAG_MD5_VALID, AttachmentBlock};
use crate::blocks::common::{BlockHeader, BlockParse, read_string_block_via_reader};
use crate::blocks::dz_block::MAX_DEFLATE_RATIO;
use crate::error::MdfError;
use crate::io::{ByteRangeReader, is_gap};
use crate::types::AttachmentInfo;

/// One file attachment of an index: its metadata and where its embedded
/// data starts in the file (`info.embedded_size` bytes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct IndexedAttachment {
    /// The attachment's contract metadata.
    pub info: AttachmentInfo,
    /// File offset of the embedded data (meaningless for an external file).
    pub data_offset: u64,
}

/// Upper bound on an `##AT` block's link count (it defines four): a larger
/// count is a corrupt block, not one worth reading.
const MAX_AT_LINKS: u64 = 1024;

/// Walk the `##AT` chain starting at `first` (the `##HD` block's
/// `hd_at_first` link). Only the blocks' fixed parts and the text blocks they
/// reference are read — never the embedded data.
///
/// With a probing reader a miss stops the walk (the caller retries once the
/// recorded ranges are supplied). Nothing past `file_size` is ever requested:
/// a block that would reach beyond it is an error.
pub(crate) fn walk<R>(reader: &mut R, first: u64, file_size: u64) -> Result<Vec<IndexedAttachment>, MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let mut out = Vec::new();
    walk_into(reader, first, file_size, &mut out).map_err(damaged)?;
    Ok(out)
}

/// [`walk`], keeping the attachments read before a broken block: the list,
/// and the error that stopped the walk, if any. Index builds use this so a
/// corrupt attachment chain never makes the rest of the file unreadable.
pub(crate) fn walk_lenient<R>(reader: &mut R, first: u64, file_size: u64) -> (Vec<IndexedAttachment>, Option<MdfError>)
where
    R: ByteRangeReader<Error = MdfError>,
{
    let mut out = Vec::new();
    let error = walk_into(reader, first, file_size, &mut out).err().map(damaged);
    (out, error)
}

/// An index keeps only the text of the error (`MdfError::from_text`), so give
/// kinds the text cannot restore one that it can: every reader then reports
/// the same.
fn damaged(error: MdfError) -> MdfError {
    match error {
        MdfError::BlockIDError { .. } | MdfError::TooShortBuffer { .. } => MdfError::InvalidFile(error.to_string()),
        other => other,
    }
}

fn walk_into<R>(reader: &mut R, first: u64, file_size: u64, out: &mut Vec<IndexedAttachment>) -> Result<(), MdfError>
where
    R: ByteRangeReader<Error = MdfError>,
{
    let mut seen = HashSet::new();
    let mut budget = CopyBudget::for_metadata(file_size);
    let mut addr = first;
    while addr != 0 {
        if !seen.insert(addr) {
            return Err(MdfError::BlockLinkError(format!(
                "cycle detected in attachment linked list at address {addr:#x}"
            )));
        }
        let beyond = |len: u64| {
            addr.checked_add(len).is_none_or(|end| end > file_size).then(|| {
                MdfError::InvalidFile(format!(
                    "##AT block at {addr:#x} reaches past the end of the file ({file_size} bytes)"
                ))
            })
        };
        if let Some(e) = beyond(24) {
            return Err(e);
        }
        let head = match reader.read_range(addr, 24) {
            Ok(bytes) => bytes,
            Err(e) if is_gap(reader, &e) => break,
            Err(e) => return Err(e),
        };
        let header = BlockHeader::from_bytes(&head)?;
        if header.id != AttachmentBlock::ID {
            return Err(MdfError::BlockIDError {
                actual: header.id,
                expected: AttachmentBlock::ID.to_string(),
            });
        }
        if header.links_nr > MAX_AT_LINKS {
            return Err(MdfError::InvalidFile(format!(
                "##AT block at {addr:#x} declares {} links",
                header.links_nr
            )));
        }
        let fixed_len = AttachmentBlock::fixed_len(&header)?;
        if let Some(e) = beyond(header.block_len) {
            return Err(e);
        }
        let bytes = match reader.read_range(addr, fixed_len) {
            Ok(bytes) => bytes,
            Err(e) if is_gap(reader, &e) => break,
            Err(e) => return Err(e),
        };
        let block = AttachmentBlock::from_bytes(&bytes)?;
        let info = AttachmentInfo {
            file_name: read_string_block_via_reader(reader, block.file_name_addr)?,
            mime_type: read_string_block_via_reader(reader, block.mime_type_addr)?,
            comment: read_string_block_via_reader(reader, block.comment_addr)?,
            embedded: block.is_embedded(),
            compressed: block.is_compressed(),
            original_size: block.original_size,
            embedded_size: if block.is_embedded() { block.embedded_size } else { 0 },
            md5: block.has_md5().then(|| hex(&block.md5)),
        };
        budget.texts([&info.file_name, &info.mime_type, &info.comment])?;
        out.push(IndexedAttachment {
            info,
            data_offset: addr + block.payload_offset(),
        });
        addr = block.next_at_addr;
    }
    Ok(())
}

/// The attachment at `index`, which must be embedded (its data is in the file).
pub(crate) fn embedded(list: &[IndexedAttachment], index: usize) -> Result<&IndexedAttachment, MdfError> {
    let entry = list.get(index).ok_or_else(|| {
        MdfError::InvalidArgument(format!(
            "attachment index {index} is out of range (the file has {} attachment{})",
            list.len(),
            if list.len() == 1 { "" } else { "s" }
        ))
    })?;
    if !entry.info.embedded {
        return Err(MdfError::InvalidArgument(format!(
            "attachment {index} ('{}') is a reference to an external file, not embedded data",
            entry.info.file_name.as_deref().unwrap_or("")
        )));
    }
    Ok(entry)
}

/// The original data of an attachment from its stored bytes: decompressed
/// when compressed, and checked against the MD5 checksum when it has one.
pub(crate) fn decode(info: &AttachmentInfo, stored: Vec<u8>) -> Result<Vec<u8>, MdfError> {
    if stored.len() as u64 != info.embedded_size {
        return Err(MdfError::InvalidArgument(format!(
            "attachment data is {} bytes, expected {}",
            stored.len(),
            info.embedded_size
        )));
    }
    let data = if info.compressed {
        if info.original_size > info.embedded_size.saturating_mul(MAX_DEFLATE_RATIO).saturating_add(64) {
            return Err(MdfError::InvalidFile(format!(
                "attachment original size {} is impossible for {} compressed bytes",
                info.original_size, info.embedded_size
            )));
        }
        let limit = usize::try_from(info.original_size).map_err(|_| {
            MdfError::Unsupported(format!(
                "attachment original size {} does not fit in memory",
                info.original_size
            ))
        })?;
        let data = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&stored, limit)
            .map_err(|e| MdfError::InvalidFile(format!("cannot decompress attachment data: {:?}", e.status)))?;
        if data.len() as u64 != info.original_size {
            return Err(MdfError::InvalidFile(format!(
                "decompressed attachment is {} bytes, expected {}",
                data.len(),
                info.original_size
            )));
        }
        data
    } else {
        stored
    };
    if let Some(expected) = &info.md5 {
        let actual = hex(&Md5::digest(&data));
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(MdfError::InvalidFile(format!(
                "attachment MD5 checksum mismatch (stored {expected}, computed {actual})"
            )));
        }
    }
    Ok(data)
}

/// An `##AT` block (links left at 0) and its payload for embedding `data`,
/// zlib-compressed when `compress`, with a valid MD5 checksum.
pub(crate) fn encode(data: &[u8], compress: bool) -> (AttachmentBlock, Vec<u8>) {
    let payload = if compress {
        miniz_oxide::deflate::compress_to_vec_zlib(data, 6)
    } else {
        data.to_vec()
    };
    let mut flags = AT_FLAG_EMBEDDED | AT_FLAG_MD5_VALID;
    if compress {
        flags |= AT_FLAG_COMPRESSED;
    }
    let block = AttachmentBlock {
        flags,
        md5: Md5::digest(data).into(),
        original_size: data.len() as u64,
        embedded_size: payload.len() as u64,
        ..AttachmentBlock::default()
    };
    (block, payload)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
