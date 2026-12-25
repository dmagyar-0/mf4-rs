---
paths:
  - "src/blocks/**"
  - "src/parsing/**"
---

# Block and parsing layers

## Blocks (`src/blocks/`)

- `common.rs` helpers: **never add to an address or length read from a file yourself** (it can be `u64::MAX`). `slice_at(data, addr, len)`, `bytes_from(data, addr, min)`, `block_at(data, addr)` (header + the block's bytes) and `body(&header, bytes)` are checked; `read_string_block()` dispatches on `##TX` vs `##MD`. `check_stored_lengths` refuses a data block list whose blocks claim more bytes than the file holds (blocks listed repeatedly): call it after collecting any chain of data blocks
- `IdentificationBlock` (64 bytes) - File identification, version validation (>= 4.10 required)
- `HeaderBlock` (104 bytes) - File header with absolute timestamp, timezone, links to data groups
- `FileHistoryBlock` (`file_history_block.rs`, 56 bytes) - `##FH` (MDF 4.1 §6.4; the spec requires ≥ 1): next link, `##MD` comment link, time. `file_history_comment(text)` builds the `<FHcomment>` XML (tool `mf4-rs`, `tool_version` = `CARGO_PKG_VERSION`), shared by the writer and `to_column_oriented`. `init_mdf_file` writes one entry (`init_mdf_file_with_history(text)` for cut / merge, which first copy the source's chain via `copy::copy_file_history_to_writer` + `prepend_file_history`; merge keeps only the first file's chain; a broken chain ends the copy, entries without an `##MD`/`##TX` comment are skipped); `FileLayout` walks the chain leniently (parses before marking an address visited, so a bad link never hides another block)
- `ChannelGroupBlock` (104 bytes; 112 with the MDF 4.2 `cg_cg_master` link) - Group metadata, record layout, invalidation byte count, `master_cg_addr` (remote master, set when flag bit 3 `CG_FLAG_REMOTE_MASTER` is present)
- `ChannelBlock` (160 bytes; +8 per `cn_at_reference`) - Channel metadata, conversion link, name resolution, invalidation bit position. The link count is variable: links 8.. hold `attachment_addrs` (`cn_attachment_nr`); the data section starts at `24 + 8 * links_nr`, so parsers must not assume 160 bytes (`reader_walk` re-reads a longer `##CN`). `to_bytes` writes the attachment links and clears the default-X flag (bit 12) it does not write. `name` is `Some` only for an array element (`Name[i]`); `Channel::name()` and `merge` prefer it over `name_addr`
- `ChannelArrayBlock` (`channel_array_block.rs`, variable) - `##CA` array composition (MDF 4.1 §6.20): dims, `ca_byte_offset_base` (signed), `ca_inval_bit_pos_base`, flags (inverse layout = column-major), axis values / cycle counts. `element_channels(cn, name, record_bytes)` expands a **CN-template, fixed-size, non-nested** array on a fixed-length data channel into one scalar `ChannelBlock` per element (`Name[i][j]`, row-major order, asammdf's naming; offset `cn_byte_offset + Σ i_k·f_k`, invalidation bit `cn_inval_bit_pos + Σ i_k·g_k`; base 0 = packed elements); anything else returns `None` and the channel stays a single (first-element) channel. A `##CA` that cannot be read (link outside the file, truncated or malformed, over `MAX_BLOCK_LEN`) also leaves the channel unexpanded — never an error — identically in `mdf_file::array_elements` and `reader_walk::read_array_elements`
- `ListDataBlock` (`list_data_block.rs`, variable) - MDF 4.2 `##LD`: `##DV` data blocks plus, with flag bit 31, one `##DI` invalidation block per data block; equal-length lists count **samples**, not bytes
- `AttachmentBlock` (`attachment_block.rs`, variable) - `##AT` (MDF 4.1 §6.11): 4 links (next, file name, MIME type, comment), flags (bit 0 embedded, bit 1 zlib-compressed, bit 2 MD5 valid), creator index, MD5, original / embedded size, then the payload. Chained from `hd_at_first`

## Parsing (`src/parsing/`)

- `MdfFile` (`mdf_file.rs`) - Opens file with `memmap2::Mmap`, parses identification block (64 bytes), header block, then walks data group → channel group → channel linked lists. Array channels are replaced by their element channels here (`expand_array_channels`) (which local `MdfIndex::from_file` / `from_bytes` builds go through via `Mdf`) and in `reader_walk.rs` (`read_array_elements`) for range-reader / URL / wasm index builds — so `Mdf`, `MdfIndex`, cut and merge all see the elements as ordinary channels. `to_column_oriented` has its own walk and still skips arrays
- `RawDataGroup` (`raw_data_group.rs`) - Wraps `DataGroupBlock` + `Vec<RawChannelGroup>`; `data_blocks()` method transparently follows `##DT`/`##DV`/`##DL` chains and `##LD` lists (`storage()` also returns where the invalidation bytes live: `Invalidation::Inline` / `Separate(##DI blocks)` / `None` for an `##LD` without `##DI`, i.e. all valid; `stored_invalidation_bytes()`). `record_sections` joins `##DV` + `##DI` back into normal records (`RecordSections::with_invalidation`), so every decoder sees `[id][data][invalidation]` records
- `RawChannelGroup` (`raw_channel_group.rs`) - Simple wrapper: `addr` (its `##CG` offset, for resolving remote-master links) + `ChannelGroupBlock` + `Vec<RawChannel>`
- `parsing/record_decoder.rs`: `RecordDecoder` (channel block + conversion + record layout) is the one decoder of `Mdf` and `MdfIndex`. It picks the way to decode once per read: whole-byte little-endian numbers with no or a linear conversion run in a tight loop (`Field`), and invalid samples are overwritten afterwards; everything else goes value by value through `decoder.rs`. Both must give the same bits
- `parallel.rs`: `map` splits work over at most 8 threads once it is worth about a millisecond (`WORTH_SPLITTING`), never inside another split, and never on wasm. `Shared` makes a result once for several threads
- Compression: `blocks/dz_block.rs` holds `DzBlock` / `DzInfo` (`##DZ`: `org_block_type`, `zip_type` 0 deflate / 1 transposition + deflate, `zip_parameter` = columns, `org_data_length`), `decompress` (zlib via `miniz_oxide`, length-checked, untransposed), `encode` (tests and tools) and `HeaderListBlock` (`##HL`). `record_stream::Section` is either a plain block or a lazily inflated one (`Zipped`, `OnceLock`); `DzBlock::decompress_shared` keeps a per-thread cache of the last 8 inflated blocks (≤ 64 MiB, keyed by the compressed bytes) so time-window probes do not re-inflate. `InflatedAhead` inflates the next few blocks of a sequential pass on several cores (at most 64 MiB waiting). `RawDataGroup::data_blocks()` and `RawChannel::records()` refuse compressed data (they can only hand out file slices); everything else (`Mdf`, cut, merge, `file_layout`) reads through `Section`
- `RawChannel` (`raw_channel.rs`) - Wraps `ChannelBlock`; `records()` returns a boxed iterator: one item per record — the whole fixed-size record, or for a VLSD channel the payload the record's offset points at. It can only hand out slices of the file, so a fixed-size record split between two data blocks is reported as an error (read through `Channel` / `Mdf` instead)
- `record_stream.rs` (crate-private) - `RecordSections` (a channel group's data blocks as one stream of fixed-size records; **records split across `##DL` fragments are reassembled**; `RawDataGroup::record_sections`) and `VlsdStream` (a VLSD channel's `##SD` / `##DZ` / `##DL`/`##HL`→`##SD` data as one virtual stream; `entry(offset)` returns a `Cow`, reassembling an entry that straddles two fragments — asammdf splits `##SD` streams every 4 MiB regardless of entries; the index's VLSD reads do the same). Used by `Channel`, `cut` and `merge`. `RecordCarry` reassembles records from sections fed one at a time (the index's range reads)
- `decode_channel_value_with_validity()` - Full MDF 4.1 spec-compliant decode with invalidation bit checking
- **Record count**: `RawDataGroup::records` and `MdfIndex::records` are one rule and must stay equal. The whole records in the data blocks count, whatever `cg_cycle_count` says. Only a group that stores no bytes per record (virtual or zero-width channels) uses its cycle count (every channel in it then has one value per record: `Records::Unstored`, `unstored_samples`; the index drops its data blocks), which `column.rs` repeats in `count_unstored_records`, limited to the records of the longest group that uses it as remote master; when no stored data confirms the count, one read is limited to `MAX_UNBACKED_RECORDS`; the inflated length a `##DZ` header states confirms only as many records as deflate can expand to (`confirms_records`). A range-reader index derives the size of an equal-length list's last block from the cycle count, so with a wrong count its time range can be off until the block is read (`complete_axis` still pairs every value with a time). `info().record_count` still reports the cycle count
- Array elements are limited per file (`ElementBudget`, charged in file order by both walks); an array beyond it stays one channel. Elements with a record byte of their own are free
- **Shared metadata** (`blocks/limits.rs`): blocks may be referred to by many others and each holds a copy, so whatever collects them for a whole file charges a `CopyBudget`. Texts, sources, attachment links, block lists and blocks with several parents are charged to one of max(1 GiB, file size), and exceeding it is an error; conversions to one of max(256 MiB, file size), and beyond it they are loaded on use. `WalkLimits` holds what one walk may use, so that both walks agree; its `visit` refuses a list that comes back to a block, but not a block in several lists. `ChannelBlock.conversion` can therefore be `None` although there is one (also when it cannot be parsed): use `load_conversion`, which gives the error
- `MdfIndex::from_range_reader` wraps the reader in `BoundedReader`: a read past the end of the file is a `TooShortBuffer` error, also from a probing reader (`io::is_gap` tells a gap from an error), and never reaches the remote reader
- `Mdf` owns `MdfFile`, which owns the `Mmap`; `ChannelGroup<'a>` / `Channel<'a>` borrow from it. Block addresses are absolute file offsets; 0 means none.

## Record layout

Each record in a data block has the layout: `[record_id (0-8 bytes)] [data bytes] [invalidation bytes]`
- `record_id_len` from `DataGroupBlock` (usually 0 for single-CG groups)
- `samples_byte_nr` from `ChannelGroupBlock` (total data bytes per record)
- `invalidation_bytes_nr` from `ChannelGroupBlock` (0 if no invalidation bits used)

### Invalidation Bits
MDF supports per-channel invalidation bits appended after the data portion of each record:
- `cn_flags` bit 0 set: all values invalid (short-circuit)
- `cn_flags` bits 0 and 1 both clear: all values valid (short-circuit)
- Otherwise: check bit at `pos_invalidation_bit` in the invalidation byte region
- If the invalidation bit is set (1), the value is INVALID

Many files use `record_id_len = 0`, but non-zero ids must be handled (several channel groups sharing one data group). `Mdf`, `MdfIndex`, cut and merge refuse such unsorted groups; only `to_column_oriented` reads them.

## VLSD

Channels with `channel_type == 1` and a non-zero `data` field store variable-length values in `##SD` (SignalDataBlock) or `##DL`→`##SD` chains. Each VLSD entry is `[u32 length][value bytes]`; each record's fixed-length field (64 bits) holds the offset of its entry in the virtual stream. Readers **follow that offset** (entries may be shared, reordered, or present for invalid records) and honour per-record invalidation bits — `Mdf` (`VlsdStream`), `RawChannel::records()` and `MdfIndex` alike.

## Conversions (`src/blocks/conversion/`)

- **Algebraic** (type 3): `formula.rs` parses the text into reverse Polish notation without recursion (variable `X`, also `X1` / `x`; powers `^` and `**`); each formula is parsed once per thread and cached (`linear::eval_formula`)
- Dependency resolution is one implementation (`resolve.rs`, over a slice or a `ByteRangeReader`): it follows `cc_ref` links into `resolved_texts`, `resolved_conversions` and `default_conversion`, refuses cycles (`ConversionChainCycle`) and chains deeper than 20, and limits the total size, because shared references are stored once per use and can grow exponentially. Links outside the file are skipped (applying the conversion then fails where the link is needed). Never read a referenced conversion outside it (`nested_at` resolves an unresolved one on the fly)
- An index build that cannot resolve a conversion, or whose `CopyBudget` is spent, stores only its address; the error then appears on the first read of that channel
- A conversion that cannot be applied (unknown type or formula, missing coefficients, broken reference) is an **error**, never the raw value; the exceptions are what the format defines (no match without a default, text or byte input of a numeric conversion, `NaN`). Tests: `tests/physical_values.rs`
- A channel without a unit has that of its conversion (`cc_md_unit`): `ChannelBlock::unit_address` in memory, `reader_walk::unit_address` in range builds. Do not read `unit_addr` alone
- When adding new conversion types, update both the `ConversionType` enum and the dispatcher in `logic.rs`
- `prepared.rs`: `Prepared` holds what one read would otherwise work out again for every sample (parsed formula, sorted keys). It must give the same value as `ConversionBlock::apply_decoded`
- Default/fallback conversions are the last `cc_ref` entry of certain types (e.g. RangeToText).
