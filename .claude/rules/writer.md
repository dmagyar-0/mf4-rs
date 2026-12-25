---
paths:
  - "src/writer/**"
---

# Writer (`src/writer/mdf_writer/`)

- Split into `init.rs` (structure creation and linking), `data.rs` (record encoding and DT block management), `io.rs` (low-level file I/O, alignment, link patching), `vlsd.rs` and `simple.rs`
- Guarantees: little-endian encoding, 8-byte alignment, zero-padding
- `simple.rs` holds the **contract writer API** (name-based, shared by all three languages): `set_start_time(ns)`, `add_channel_group(name)`, `add_channel(group, name, DataType)`, `add_time_channel` / `add_float_channel` / `add_float32_channel` / `add_int_channel` / `add_sint_channel` / `add_string_channel`, `add_linear_conversion(channel, offset, factor)`, `add_value_to_text_conversion(channel, mapping, default)`, `start_data_block(group)`. Channel linking is tracked by the writer itself (`cg_channel_ids`), so the bindings keep no ID maps.
- Underneath: the closure-based building blocks `add_channel_group_with(prev, |cg| …)`, `add_channel_with(cg, prev, |ch| …)`, `set_start_time_with(…)`, `write_linear_conversion` / `write_value_to_text_conversion`, `start_data_block_with(dg, cg, record_id_len, channels)` / `start_data_block_for_cg(cg, record_id_len)`
- `start_data_block_for_cg_raw` blocks accept `write_raw_record` only and allocate no record buffer (their record size can come from a corrupt source file)
- `new_mmap` and every other memory map go through `src/mapping.rs`, the only file that may use `unsafe` (`unsafe_code = "deny"` in `Cargo.toml`)
- Maintains `block_positions: HashMap<String, u64>` for patching links after blocks are written; `write_block_with_id()` records positions in it. A forgotten link patch produces a broken file
- Auto-splits data blocks when they exceed `MAX_DT_BLOCK_SIZE` (4MB), creating `DataListBlock` chains
- Supports two I/O backends: `PatchWriter` (`io.rs`; default, 1 MB buffer; patches bytes still in the buffer there, because a `BufWriter` flushes on every seek) and `MmapMut` (via `new_mmap`)
- `ChannelEncoder` enum provides fast per-channel encoding without dynamic dispatch per value
- Block ids come from `next_id(prefix)`, a counter per prefix; never count `block_positions`
- All record writes go through `write_one` / `write_batch` / `write_columns` / `write_raw_records` and start new blocks with `OpenDataBlock::room` + `split_dt_block`
- `write_record_u64()` / `write_records_u64()` provide optimized paths for all-unsigned-integer groups
- `update_block_link(source_id, link_offset, target_id)` patches links using logical IDs
- Several groups may have an open data block. Records always go to the end of the file, so a group whose current `##DT` is no longer last (`room_at`) continues in a new one, listed by offset when the blocks differ in length. Alternating per record costs a block per record; write in batches
- `finalize()` finishes the data blocks (and signal data) that are still open, in the order they were started, then flushes. A writer that is dropped without it leaves their record counts at 0
- `started_groups` holds the record size of every group with records, open or finished: such a group cannot be started again (the first block would be unlinked) and takes no channel behind those bytes. A group finished without records can still be started again
- Count records only after their bytes are written: after an I/O error (`new_mmap` full, disk full) the records before it must stay readable
- Ids are checked per kind (`check_group_id`, `check_channel_id`): a wrong one would patch another block
- `OpenDataBlock` tracks all state for an in-progress data block including DT fragment positions for later DL creation

## Building blocks

The contract writer methods (`add_float_channel(&cg, "Temperature")`, …) cover the common cases. Underneath, the `*_with` building blocks configure channels and channel groups using closures that receive a mutable reference to a default block:
```rust
writer.add_channel_with(&cg, parent, |ch| {
    ch.data_type = DataType::FloatLE;
    ch.name = Some("Temperature".to_string());
    ch.bit_count = 64;
})?;
```
If `bit_count` is left at 0, it defaults to `DataType::default_bits()`. Byte offsets are auto-calculated from previously added channels in the same group.

## Master channels built with the building blocks

Masters have `channel_type == 2` and `sync_type == 1`. `add_time_channel` handles this; with `add_channel_with`:
1. Create the master/time channel first via `add_channel_with()`
2. Call `writer.set_time_channel(&time_ch_id)?` (patches channel_type and sync_type in the file)
3. Pass the time channel ID as `prev_cn_id` when creating subsequent data channels (for the linked list)
