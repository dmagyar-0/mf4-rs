// Low level file and block handling utilities for MdfWriter
use super::*;
use std::collections::HashMap;
use std::io::{Seek, SeekFrom, Write};

#[cfg(not(target_arch = "wasm32"))]
use memmap2::MmapMut;
#[cfg(not(target_arch = "wasm32"))]
use std::fs::File;
#[cfg(not(target_arch = "wasm32"))]
use std::io::ErrorKind;

/// A buffered file writer that changes bytes still in the buffer there.
///
/// The writer patches a link or a length for almost every block it adds, most
/// of them close to the end of the file. `BufWriter` empties its buffer on
/// every seek, which costs a few system calls per patch.
#[cfg(not(target_arch = "wasm32"))]
struct PatchWriter {
    file: File,
    /// Bytes not yet in the file; they belong at `start`.
    buffer: Vec<u8>,
    start: u64,
    capacity: usize,
    /// Where the next write goes.
    position: u64,
    /// The file's own position, where known.
    file_position: Option<u64>,
}

#[cfg(not(target_arch = "wasm32"))]
impl PatchWriter {
    fn new(file: File, capacity: usize) -> Self {
        PatchWriter {
            file,
            buffer: Vec::with_capacity(capacity),
            start: 0,
            capacity,
            position: 0,
            file_position: Some(0),
        }
    }

    fn write_at(file: &mut File, known: &mut Option<u64>, position: u64, data: &[u8]) -> std::io::Result<()> {
        if known.take() != Some(position) {
            file.seek(SeekFrom::Start(position))?;
        }
        file.write_all(data)?;
        *known = Some(position + data.len() as u64);
        Ok(())
    }

    fn flush_buffer(&mut self) -> std::io::Result<()> {
        if !self.buffer.is_empty() {
            Self::write_at(&mut self.file, &mut self.file_position, self.start, &self.buffer)?;
            self.start += self.buffer.len() as u64;
            self.buffer.clear();
        }
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Write for PatchWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.write_all(data)?;
        Ok(data.len())
    }

    fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        let end = self.position + data.len() as u64;
        let buffer_end = self.start + self.buffer.len() as u64;
        if self.position == buffer_end {
            if self.buffer.len() + data.len() > self.capacity {
                self.flush_buffer()?;
            }
            if data.len() >= self.capacity {
                Self::write_at(&mut self.file, &mut self.file_position, self.position, data)?;
                self.start = end;
            } else {
                self.buffer.extend_from_slice(data);
            }
        } else if self.position >= self.start && end <= buffer_end {
            let at = (self.position - self.start) as usize;
            self.buffer[at..at + data.len()].copy_from_slice(data);
        } else if end <= self.start {
            Self::write_at(&mut self.file, &mut self.file_position, self.position, data)?;
        } else {
            // Partly in the buffer, or beyond it: let the file sort it out.
            self.flush_buffer()?;
            Self::write_at(&mut self.file, &mut self.file_position, self.position, data)?;
            self.start = self.start.max(end);
        }
        self.position = end;
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_buffer()?;
        self.file.flush()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Seek for PatchWriter {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let position = match to {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(by) => self.position.checked_add_signed(by),
            SeekFrom::End(by) => {
                self.flush_buffer()?;
                self.file.metadata()?.len().checked_add_signed(by)
            }
        };
        self.position = position.ok_or_else(|| std::io::Error::new(ErrorKind::InvalidInput, "invalid seek"))?;
        Ok(self.position)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PatchWriter {
    fn drop(&mut self) {
        // As `BufWriter`: errors are only seen by those who call `finalize`.
        let _ = self.flush_buffer();
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct MmapWriter {
    mmap: MmapMut,
    pos: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl MmapWriter {
    fn new(path: &str, size: usize) -> Result<Self, MdfError> {
        use std::fs::OpenOptions;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        file.set_len(size as u64)?;
        let mmap = crate::mapping::map_mut(&file)?;
        Ok(MmapWriter { mmap, pos: 0 })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Write for MmapWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let end = self.pos + buf.len();
        if end > self.mmap.len() {
            return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "mmap overflow"));
        }
        self.mmap[self.pos..end].copy_from_slice(buf);
        self.pos = end;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.mmap.flush()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Seek for MmapWriter {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let new_pos: i64 = match pos {
            SeekFrom::Start(x) => x as i64,
            SeekFrom::End(x) => self.mmap.len() as i64 + x,
            SeekFrom::Current(x) => self.pos as i64 + x,
        };
        if new_pos < 0 || new_pos as usize > self.mmap.len() {
            return Err(std::io::Error::other("invalid seek"));
        }
        self.pos = new_pos as usize;
        Ok(self.pos as u64)
    }
}

impl MdfWriter {
    /// Creates a new MdfWriter from any `Write + Seek` backend.
    ///
    /// This is the only constructor available on `wasm32-unknown-unknown`.
    /// On native targets you can pass a `std::io::Cursor<Vec<u8>>` to produce
    /// an in-memory MDF file, or a `BufWriter<File>` for on-disk output.
    pub fn new_from_writer(w: impl Write + Seek + 'static) -> Self {
        MdfWriter {
            file: Box::new(w),
            offset: 0,
            block_positions: HashMap::new(),
            open_dts: HashMap::new(),
            sd_buffers: HashMap::new(),
            id_counters: HashMap::new(),
            attachment_count: 0,
            last_dg: None,
            cg_to_dg: HashMap::new(),
            cg_offsets: HashMap::new(),
            cg_channels: HashMap::new(),
            cg_channel_ids: HashMap::new(),
            channel_map: HashMap::new(),
            cg_inval_bytes: HashMap::new(),
            started_groups: HashMap::new(),
        }
    }

    /// Creates a new MdfWriter for the given file path using a 1 MB internal
    /// buffer. Use [`new_with_capacity`](Self::new_with_capacity) to customize the buffer size.
    ///
    /// Not available on `wasm32-unknown-unknown`; use [`new_from_writer`](Self::new_from_writer) instead.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new(path: &str) -> Result<Self, MdfError> {
        Self::new_with_capacity(path, 1_048_576)
    }

    /// Creates a new MdfWriter with a buffer of `capacity` bytes.
    ///
    /// Not available on `wasm32-unknown-unknown`; use [`new_from_writer`](Self::new_from_writer) instead.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_with_capacity(path: &str, capacity: usize) -> Result<Self, MdfError> {
        let file = File::create(path).map_err(|e| MdfError::at_path(e, "create", path))?;
        Ok(Self::new_from_writer(PatchWriter::new(file, capacity)))
    }

    /// Creates a new MdfWriter that writes to an open, empty file.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn from_file(file: File) -> Self {
        Self::new_from_writer(PatchWriter::new(file, 1_048_576))
    }

    /// Creates a new MdfWriter backed by a memory-mapped file of the given size.
    ///
    /// Nobody else may use the file while the writer lives, and it must not be
    /// open as an [`Mdf`](crate::Mdf): an existing file is overwritten in
    /// place, and truncating a mapped file can terminate the process (`SIGBUS`).
    ///
    /// `size` must cover every block written, including the ~430 bytes of
    /// `##ID`, `##HD` and `##FH` history that [`MdfWriter::init_mdf_file`]
    /// writes before any data.
    ///
    /// Not available on `wasm32-unknown-unknown`; use [`new_from_writer`](Self::new_from_writer) instead.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_mmap(path: &str, size: usize) -> Result<Self, MdfError> {
        Ok(Self::new_from_writer(MmapWriter::new(path, size)?))
    }

    /// Writes a block to the file, aligning to 8 bytes and zero-padding as needed.
    /// Returns the starting offset of the block in the file.
    pub fn write_block(&mut self, block_bytes: &[u8]) -> Result<u64, MdfError> {
        let padding = (self.offset.next_multiple_of(8) - self.offset) as usize;
        self.write_bytes(&[0u8; 8][..padding])?;
        let block_start = self.offset;
        self.write_bytes(block_bytes)?;
        Ok(block_start)
    }

    /// Append `bytes` to the file as they are.
    pub(super) fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), MdfError> {
        self.file.write_all(bytes)?;
        self.offset += bytes.len() as u64;
        Ok(())
    }

    /// An unused block id: `<prefix>_<number>`.
    pub(super) fn next_id(&mut self, prefix: &'static str) -> String {
        let counter = self.id_counters.entry(prefix).or_insert(0);
        loop {
            let id = format!("{prefix}_{counter}");
            *counter += 1;
            // `write_block_with_id` is public, so an id may be taken.
            if !self.block_positions.contains_key(&id) {
                return id;
            }
        }
    }

    /// Writes a block to the file and tracks its position with the given ID.
    pub fn write_block_with_id(&mut self, block_bytes: &[u8], block_id: &str) -> Result<u64, MdfError> {
        let block_start = self.write_block(block_bytes)?;
        self.block_positions.insert(block_id.to_string(), block_start);
        Ok(block_start)
    }

    /// Retrieves the file position of a previously written block.
    pub fn get_block_position(&self, block_id: &str) -> Option<u64> {
        self.block_positions.get(block_id).copied()
    }

    /// Updates a link (u64 address) at a specific offset in the file.
    pub fn update_link(&mut self, offset: u64, address: u64) -> Result<(), MdfError> {
        self.patch(offset, &address.to_le_bytes())
    }

    /// Overwrite bytes at `offset`, then continue at the end of the file.
    fn patch(&mut self, offset: u64, bytes: &[u8]) -> Result<(), MdfError> {
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(bytes)?;
        self.file.seek(SeekFrom::Start(self.offset))?;
        Ok(())
    }

    fn patch_block(&mut self, block_id: &str, field_offset: u64, bytes: &[u8]) -> Result<(), MdfError> {
        let block_pos = self
            .get_block_position(block_id)
            .ok_or_else(|| MdfError::InvalidArgument(format!("Block '{}' not found", block_id)))?;
        self.patch(block_pos + field_offset, bytes)
    }

    /// Updates a link using block IDs instead of raw offsets.
    pub fn update_block_link(&mut self, source_id: &str, link_offset: u64, target_id: &str) -> Result<(), MdfError> {
        let source_pos = self
            .get_block_position(source_id)
            .ok_or_else(|| MdfError::InvalidArgument(format!("Source block '{}' not found", source_id)))?;
        let target_pos = self
            .get_block_position(target_id)
            .ok_or_else(|| MdfError::InvalidArgument(format!("Target block '{}' not found", target_id)))?;
        let link_pos = source_pos + link_offset;
        self.update_link(link_pos, target_pos)
    }

    pub(super) fn update_block_u32(&mut self, block_id: &str, field_offset: u64, value: u32) -> Result<(), MdfError> {
        self.patch_block(block_id, field_offset, &value.to_le_bytes())
    }

    pub(super) fn update_block_u8(&mut self, block_id: &str, field_offset: u64, value: u8) -> Result<(), MdfError> {
        self.patch_block(block_id, field_offset, &value.to_le_bytes())
    }

    pub(super) fn update_block_u64(&mut self, block_id: &str, field_offset: u64, value: u64) -> Result<(), MdfError> {
        self.patch_block(block_id, field_offset, &value.to_le_bytes())
    }

    /// Returns the current file offset (for block address calculation).
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Finalizes the file: finishes the data blocks that are still open, as
    /// [`finish_data_block`](Self::finish_data_block) does, and flushes
    /// everything to disk.
    pub fn finalize(mut self) -> Result<(), MdfError> {
        let finished = self.finish_open_blocks();
        self.file.flush()?;
        finished
    }

    /// Finish what is still open, in the order it was started. An error does
    /// not keep the other blocks from being finished; the first is returned.
    fn finish_open_blocks(&mut self) -> Result<(), MdfError> {
        let mut result = Ok(());
        let mut groups: Vec<(u64, String)> = (self.open_dts.iter())
            .map(|(id, dt)| (dt.dt_positions[0], id.clone()))
            .collect();
        groups.sort();
        for (_, id) in groups {
            result = result.and(self.finish_data_block(&id));
        }
        let mut channels: Vec<(Option<u64>, String)> = (self.sd_buffers.keys())
            .map(|id| (self.get_block_position(id), id.clone()))
            .collect();
        channels.sort();
        for (_, id) in channels {
            result = result.and(self.finish_signal_data_block(&id));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::PatchWriter;
    use std::io::{Cursor, Read, Seek, SeekFrom, Write};

    /// Random writes, seeks and flushes leave the bytes a memory buffer gets.
    #[test]
    fn patch_writer_equals_a_memory_buffer() {
        let mut seed = 1u64;
        let mut random = move |below: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % below
        };
        for capacity in [0, 1, 7, 64] {
            for _ in 0..200 {
                let mut file = tempfile::tempfile().unwrap();
                let mut writer = PatchWriter::new(file.try_clone().unwrap(), capacity);
                let mut model = Cursor::new(Vec::new());
                for step in 0..60u8 {
                    match random(10) {
                        // Mostly append and patch, as the MDF writer does.
                        0..=5 => {
                            let data = vec![step + 1; random(20) as usize];
                            writer.write_all(&data).unwrap();
                            model.write_all(&data).unwrap();
                        }
                        6..=8 => {
                            let length = model.get_ref().len() as u64;
                            let to = [random(length + 5), length, length.saturating_sub(random(9))][random(3) as usize];
                            assert_eq!(writer.seek(SeekFrom::Start(to)).unwrap(), to);
                            model.seek(SeekFrom::Start(to)).unwrap();
                        }
                        _ => writer.flush().unwrap(),
                    }
                }
                drop(writer);
                let mut written = Vec::new();
                file.seek(SeekFrom::Start(0)).unwrap();
                file.read_to_end(&mut written).unwrap();
                assert_eq!(&written, model.get_ref());
            }
        }
    }
}
