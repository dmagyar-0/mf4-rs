# WRITER AND INTEROP

Test programs: `$S/work/writer/{t1..t5}.py` (run in that folder with `PYTHONPATH=py venv/bin/python -W ignore tN.py`; asammdf 8.7.2, Python module copied from the v6.0.0 build of another reviewer) and `$S/work/writer/rs` (binary `target/debug/wr`, run inside `rs/`). "All readers" = `Mdf`, `MdfIndex` and asammdf.

## WRI-1: `finalize()` with an open data block succeeds and loses the records
- Severity high, effort S, reproduced (Python; the same core code serves Rust and TypeScript).
- Where: `src/writer/mdf_writer/io.rs:339` (`finalize` only flushes).
- Problem: without `finish_data_block`, the `##DT` length stays 24, the cycle count 0 and VLSD payloads stay in memory. `finalize()` returns Ok and the file is valid but empty. `writer.md` mentions the requirement; `docs/API.md` lists the step but not the consequence.
- Repro: t1.py `no_finish`: `start_data_block(g)`, 5 × `write_record`, `finalize()` → no error; all readers give 0 records.
- Fix: `finalize` finishes every open block (in a fixed order, e.g. by start position), then flushes. Alternative: return an error; but `finalize` consumes the writer, so the data would still be lost. Open `sd_buffers` (building blocks) should be an error or finished too.
- Impact: only files that lost data today change. No signature change. Update API.md in the same change.
- Test: contract scenario without `finish_data_block`, several open groups, one with strings; same bytes / values as with it.

## WRI-2: a second `start_data_block` on a finished group discards the first records
- Severity high, effort S, reproduced.
- Where: `src/writer/mdf_writer/data.rs` `open_block` (relinks `dg_data`), `finish_data_block` (overwrites the cycle count). Only a block that is still open is refused.
- Repro: t1.py `restart`: write 2 records, finish, start, write 1, finish → no error; all readers give only the last record `t=[2.]`, `v=[3.]`.
- Fix: remember finished groups and return `InvalidArgument` from all three `start_data_block*` functions. (Continuing the group is possible, but is a feature.)
- Impact: a call sequence that silently lost data becomes an error.
- Test: start/finish/start gives an error and the first records are still readable.

## WRI-3: channels can be added after `start_data_block`; they read as made-up values
- Severity medium, effort S, reproduced.
- Where: `src/writer/mdf_writer/init.rs` `add_channel_impl` has no check. Attachments and conversions do refuse an open block (`ensure_no_open_data_block`).
- Repro: t1.py `chan_after_start` and `chan_after_finish`: `add_float_channel(g,'late')` succeeds. The channel lies outside the 16-byte record: `Mdf`/`MdfIndex` give `[nan nan]`, asammdf `[0. 0.]`. `write_record` still expects the old number of values.
- Fix: refuse when this group has been started (same per-group state as WRI-2). Other groups may still get channels while a block is open (works today, keep it). cut/merge add channels before starting, so they are unaffected.
- Impact: an invalid file becomes an error.
- Test: add a channel after start and after finish → error; add a new group while another is open → still works.

## WRI-4: value-to-text conversions with 65,535 or more entries wrap and give wrong labels
- Severity medium, effort S, reproduced.
- Where: `init.rs` `write_value_to_text_conversion`: `(mapping.len() + 1) as u16`, `mapping.len() as u16`.
- Repro: t1.py `vt_many`, 65,537 pairs `(i, "t<i>")`; raw `[0,1,2,65536]` → ours `['t0','t1','t1','t1']`, asammdf `[t0,def,def,def]`; no error. 65,534 is the largest count both fields can hold; at 65,535 `cc_ref_count` wraps to 0 (our readers still cope).
- Fix: `u16::try_from(mapping.len() + 1)` → `InvalidArgument`, before any block is written.
- Impact: error instead of a corrupt conversion.
- Test: 65,534 pairs round-trip, 65,535 refused.

## WRI-5: value-to-text keys beyond 2^53 are rounded and can take another key's label
- Severity low, effort S, reproduced.
- Where: same function, `*v as f64`. MDF stores these keys as f64, so they cannot be exact.
- Repro: t1.py `vt`: mapping `[(2**53,'A'),(2**53+1,'B')]`, raw `[2**53, 2**53+1]` → ours `['A','A']`, no error.
- Fix: refuse a key that does not survive `i64 → f64 → i64`.
- Impact: exactly representable large keys keep working; others become an error.
- Test: `2^53+1` refused, `2^60` accepted.

## WRI-6: 16-bit floats (written by asammdf) read as NaN without an error
- Severity high, effort M, reproduced.
- Where: `src/parsing/decoder.rs` lines 203-240 (f64 path) and 411-445 (`_ => None`): only 32 and 64 bits are decoded.
- Problem: asammdf writes a `float16` array as `FloatLE`, 16 bits. `None` / NaN looks like "invalid sample", and metadata lists a normal channel. Not mentioned in the rules, API.md or the comparison document.
- Repro: t5.py: `Signal(np.array([1,2.5,-3,65504],dtype='f2'), ...)` saved by asammdf → `read('h').values` and `values('h')` are `[nan nan nan nan]`; `channel('h')` = `FloatLE`, `bit_count=16`. Same in `MdfIndex` and after cut, merge and column conversion (these copy the raw bytes).
- Fix: decode binary16 to f64 (about 15 lines, no dependency) in both decoders, both byte orders. Other widths should give `Unsupported` rather than NaN; that second part changes more, so decide it separately.
- Impact: NaN becomes the right value. Writer unchanged (still refuses 16-bit floats).
- Test: all 65,536 bit patterns against a table, or an asammdf file with `<f2` and `>f2`, for `Mdf` and `MdfIndex`.

## WRI-7: `add_channel_group_with(Some(prev), …)` returns another group's data
- Severity medium (building block, not the contract API), effort S, reproduced.
- Where: `init.rs` `add_channel_group_with`: always makes a new `##DG`, but with `prev_cg_id` links the new `##CG` behind `prev` in the *previous* data group. The new `##DG` gets the data and has no channel group.
- Repro: rs `prev_cg`: group a writes x = 1, 11; group b (`Some(&a)`) writes y = 2, 12 → `Mdf` and `MdfIndex` give y = `[1.0, 11.0]`, no error. `tests/index.rs:469` calls it this way but checks only the names.
- Fix: with its own data group a channel group is always the first one, so link it to the new `##DG` and ignore `prev_cg_id` (document that). Callers that want one data group have `add_channel_group_with_dg`.
- Impact: signature unchanged; files that were wrong become right.
- Test: extend `tests/index.rs:469` to compare the values of both groups.

## WRI-8: `init_mdf_file` called late or twice gives an unreadable or empty file, reported as success
- Severity low (clear misuse, but every later call returns Ok), effort S, reproduced.
- Where: `init.rs` `init_mdf_file_with_history` (no state check), `add_data_group` (writes its block before it finds that `hd_block` is missing).
- Repro: t5.py: `add_channel_group` before init → error "Source block 'hd_block' not found" (caught), then the correct sequence → `finalize` Ok, but the file starts with `##DG` and no reader opens it. t1.py `noinit2`: init twice, then a normal group → Ok, all readers show no groups (the group hangs on the second `##HD`).
- Fix: `init_mdf_file` returns `InvalidArgument` unless `offset == 0`; `add_data_group` checks for `hd_block` before writing.
- Impact: errors where the file was broken. Check that nobody relies on `write_block` before init (nothing in the repository does so for a readable file as far as I looked).
- Test: both sequences.

## WRI-9: an I/O error while starting a new block inflates the record count
- Severity low, effort S, reproduced with `new_mmap`.
- Where: `data.rs` `split_dt_block`: adds `record_count` to the total and pushes the size *before* `write_dt_header` can fail; `record_count` is reset only afterwards.
- Repro: rs `mmap 4195100` (file full exactly at the 4 MB split): 524,285 records written, `write_record` fails twice, `finish_data_block` and `finalize` → Ok, declared record count 1,572,855 (3×); values are the right 524,285.
- Fix: write the header first, then update the totals.
- Impact: none on success (same order of bytes in the file).
- Test: this case; or an in-memory sink that fails at a chosen offset.

## WRI-10: a `ByteArray` value longer than a fixed-width channel is cut off silently
- Severity low (building block), effort S, reproduced / read.
- Where: `data.rs` `ChannelEncoder::encode`, `Bytes` arm: `data.len().min(*bytes)`. A shorter value is padded with zeros.
- Repro: rs `bytes_trunc`: 16-bit `ByteArray` channel, `ByteArray(vec![1,2,3,4])` → Ok. Truncation itself is by reading the arm. Contract channels are variable-length and unaffected.
- Fix: refuse longer values, as integers that do not fit are; keep padding shorter ones.
- Impact: an error instead of lost bytes; a caller relying on truncation would notice.
- Test: longer refused, equal and shorter accepted.

## WRI-11: text with an embedded NUL is written but reads back cut off
- Severity low, effort S, reproduced.
- Where: `data.rs` `encode_text`; `src/blocks/text_block.rs` (names, comments, labels).
- Repro: t1.py `strings`: `'é\0x'` in Utf8/Latin1/Utf16 channels reads as `'é'`, group name `'gr\0oup'` as `gr`. `ByteArray` keeps the bytes. MDF text ends at NUL, so the readers are right.
- Fix: refuse interior NULs in names and text values, or document it. Allow trailing NULs (padding from other tools). I would only document it: refusing whole records for a stray NUL may be worse for loggers.
- Impact: none if documented.

## WRI-12: `start_time_ns` and `cut_mdf_by_utc` treat a local-time header as UTC
- Severity low, effort S (document), start time reproduced, cut read.
- Where: `src/cut.rs` `cut_mdf_by_utc`, `Mdf::start_time_ns`; `time_flags` bit 0 ("local time") is copied but never looked at. API.md promises "nanoseconds since the Unix epoch".
- Repro: t4.py: asammdf file with a naive start time 2024-07-01 12:00 → `time_flags = 1`; ours gives 1719835200000000000, which is 12:00 **UTC**. The file does not say which zone was meant, so it cannot be converted; a UTC cut is off by the recorder's zone.
- Fix: document it in API.md and at `cut_mdf_by_utc`. Refusing the cut would break users who know their files.

## Checked and fine
- Block structure of every output (own walker over all links): 8-byte alignment, lengths inside the file, link counts, no overlaps, `##HD/DG/CG/CN/FH` sizes; for writer, cut, merge and column output.
- 4 MB boundary: records −1 / 0 / +1 around one full block and 0 / +1 around two, by `write_columns`; −1 / 0 / +1 by `write_record`. Values and times equal in all readers, also after cut, merge and column conversion.
- Strings: entry just under / over the 4 MB limit, 5 and 9 MB strings, empty strings, no records; all readers, all three tools.
- Four groups written in random turns (unequal block lengths, `##DL` offsets), strings in two of them, one finished early; all readers and tools.
- Zero records, group never started, group without channels, a comment or raw block written while a block is open.
- 12-bit integers, refused values, NaN / inf, `f32` overflow to inf (documented rounding).
- Attachments (empty, 1 byte, 300 KB, compressed or not, non-ASCII names): MD5 and bytes in all readers and tools; asammdf attachments read back.
- Start time in ns, history entries, time flags kept by cut, merge and column conversion; UTF-8 names, units and comments with `<&>`.
- asammdf → `Mdf`/`MdfIndex`, 70,000 samples per channel (every 7th value compared), versions 4.10 and 4.11 with no / deflate / transposed compression, 4.20 column-oriented uncompressed: all integer widths, f4/f8, both byte orders, invalidation bits, linear, rational, algebraic, table, range and text conversions, UTF-8 / Latin-1 / UTF-16 strings, byte arrays, a 2×3 array, bool, units; plus full cut, windowed cut, merge and column conversion of the 4.10/4.11 files (none and transposed). Two differences are asammdf's: range-to-value results shifted, and an upper float bound taken as inclusive.
- Not tested: files over 4 GiB and strings over 4 GiB (`as u32` length prefix in `data.rs` and `vlsd.rs`, seen by reading only; not reported as it needs one 4 GiB value), text-to-value conversions, compressed 4.20 files, bus logging, events.
