# PORT: portability and integer widths (v6.0.0, 43ebfe7)

## PORT-1 The writer cuts a record length over 4 GiB to 32 bits, then panics
**Severity low · effort S · reproduced (64-bit Linux, debug build)** · `src/writer/mdf_writer/data.rs:462-482` (`let data_bytes = record_bytes as u32`), panic at `data.rs:103`
- Problem: `record_bytes` is `byte_offset + ceil(bits / 8)` in `usize`; `as u32` drops the high part, so the record buffer is shorter than the channel's offset.
- Repro (Rust, `$S/work/port/w/src/main.rs`): `add_channel_with(.., |c| { UnsignedIntegerLE, bit_count = 64, byte_offset = u32::MAX - 3 })`, `start_data_block_for_cg(&cg, 0)` -> `Ok(())`; then
  `write_record(&cg, &[UnsignedInteger(7)])` -> `panicked at data.rs:103: range start index 4294967292 out of range for slice of length 4`.
- Only the low-level Rust closure API can set such an offset; normal input does not reach it.
- Fix: `u32::try_from(record_bytes)` -> `InvalidArgument` before anything is written (`copy.rs` already does this for its records). Same pattern, read only:
  `init.rs:412` `*off as u32` (auto-placed offset once the group's fields pass 4 GiB: channels would overlap), and `payload.len() as u32` in `data.rs:393`, `vlsd.rs:40`
  (a value of 4 GiB or more gets a wrong length prefix; `writer.md` lists it as untested).
- Impact: an error instead of a panic / wrong file. No API change. Test: the repro, expecting `InvalidArgument`.

## PORT-2 "Buffer too small" shows wrong sizes for files over 4 GiB on 32-bit targets
**Severity low · effort S · read** · `src/io/mod.rs:108, 255, 495`, `src/io/http.rs:442-443`, `src/parsing/source_info.rs:96-97`
- `file_size as usize` wraps on wasm32 / 32-bit: a 5 GiB file is reported as "got 1073741824". `too_short` and `wasm.rs:1480` already saturate; these places do not.
- Message (and the public `TooShortBuffer` fields) only. `CachingRangeReader::ensure_chunks` also uses `actual` as the file end, but its range guard rejects a wrapped value, so no data is affected.
- Fix: make `MdfError::too_short` take `actual: u64`, saturate, and use it at all of these places. Impact: message text on 32-bit only.

## PORT-3 "The output may be one of the inputs" lacks the Windows limit
**Severity low (docs) · effort S · read; not run on Windows** · `docs/API.md:389`, doc comments of `cut.rs`, `merge.rs`, `column.rs`
- `output_file.rs` and `mapping.rs` themselves say that Windows refuses to replace a mapped file. The tools drop their own mappings first, but a caller who still holds an `Mdf` on that path
  (`m = Mdf.from_file("a.mf4"); cut_mdf_by_time("a.mf4", "a.mf4", ...)`) should get a bare OS error from the rename there, while it works on Unix. The existing file is kept, so no data is lost.
- Fix: one sentence in the docs ("on Windows, close every `Mdf` open on the output first"); optionally name the output path in the error. No API change. Needs the Windows CI job of DOC-8 to confirm.

## Checked and fine
- **wasm32 with files over 4 GiB (run in node, existing release wasm build of this version, `$S/work/port/big.mjs`)**: synthetic 24.3 GiB source, metadata at 5 GiB, one 10.4 GiB `##DT` at 6 GiB, one 7.8 GiB `##SD`
  after it, 700 M records. `MdfIndex.fromRangeSource` and `read` of a VLSD channel with its time axis are right at records 0, 268,435,455 (stream offset crosses 2^32), 400,000,000 and the last three
  (VLSD offsets up to 8.4e9), and for a time window at 600,000 s. Largest request 256 KiB.
- `toColumnOrientedStream` on wasm32 with metadata at 5 GiB and data at 6 GiB (1000 records): row count, first and last value right.
- wasm32, record lengths that wrap 32 bits (record id + `cg_data_bytes` + invalidation bytes >= 2^32, five forged variants; `sections.rs:216`, `byte_ranges.rs:116`): `read` gives 0 records from `Mdf` and `MdfIndex`,
  `byteRanges` gives nothing or an error; no panic or made-up values. (Unwindowed reads only.)
- By reading: `slice_at` / `bytes_from` / `##DZ` lengths use `try_from`; casts of `offset - base` in `sections.rs`, `decode.rs`, `record_stream.rs` index a buffer already in memory; capacities from counts are capped or hints;
  `bit_count`, `byte_offset`, `links_nr` casts are widening or follow a length check; array offsets go through `try_from`; copied records use `u32::try_from`; `##DT` / `##SD` blocks are split at 4 MiB.
- wasm bindings: sizes and offsets cross as `f64` with a safe-integer check; group positions are limited to `u32`. The `usize` attachment index is in `bind.md`, `cc_ref_count as u16` in `writer.md` (WRI), the 2 GiB limit of `Mdf` in `bind.md`.
- Windows by reading: temporary file is in the output's directory and closed before the rename; inputs are unmapped before it; `canonicalize`'s `\\?\` paths are only used internally; `may_be_same_file` is always `true` off Unix, so the
  in-place fallback is never used when there are inputs (safe side); `KeptMapping` keeps nothing on Windows, so an index does not lock its source between reads.
- Not tested: any Windows or 32-bit native run; a VLSD window whose offsets lie over 4 GiB apart on wasm32; a full 32-bit clippy cast list (casts were listed with grep).
