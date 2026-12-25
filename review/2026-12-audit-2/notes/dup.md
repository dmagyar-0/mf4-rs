# Duplication and design (DUP2)

Reproduction program for all "reproduced" findings: `findings/dup_drift.rs` (with `dup_drift.Cargo.toml`; already built in `work/dup`).
Run: `cd $S/work/dup && CARGO_TARGET_DIR=$S/work/dup/target cargo run -j2 -- $S/work/dup`. It writes a file with `MdfWriter`, patches links or appends blocks, and prints what `Mdf`, `MdfIndex`, cut, merge and `to_column_oriented` do. All outputs below are from v6.0.0 (43ebfe7).
Line counts are estimates by reading; no refactor was tried out.

## DUP2-1 Cut and merge turn a channel with an unreadable conversion into one with wrong values
- **Severity:** high (wrong data without an error, but only from a corrupt input) · **Effort:** S · **Evidence:** reproduced
- **Where:** `src/copy.rs:696` (link outside the file gives 0), `:731` (cache placeholder 0 for a `##CC` being visited). The twin `src/column.rs:1707` `Copier::copy_inner` refuses both.
- **Problem:** the two deep copiers differ. `clone_nested` writes a NIL link for a conversion it cannot read, so the output is a *valid* file whose channel has no conversion (raw counts) or no default. The source is refused by every reader.
- **Reproduction** (raw 0..3, linear `5 + 2x`; `cn_cc_conversion` patched to `1 << 40`):
```
Mdf / MdfIndex  ERR TooShortBuffer
cut             OK    read of output: [0, 1, 2, 3]     <- unscaled, true values are [5, 7, 9, 11]
merge           OK    read of output: [0, 1, 2, 3, 0, 1, 2, 3]
column          ERR TooShortBuffer
```
  Value-to-text whose default reference is the conversion itself:
```
Mdf / MdfIndex  ERR ConversionChainCycle
cut             OK    read of output: [0, "one", "two", 3]
column          ERR ConversionChainCycle
```
- **Fix:** in `clone_nested`, give an error for (a) a channel's conversion link that is outside the file and (b) a `cc_ref` that leads back to a `##CC` being copied. Leave the rest lenient: a nested `cc_ref` outside the file is skipped by the readers too (the same values come out), and names, units, comments, sources and `cc_cc_inverse` (see DUP2-3) do not change values.
- **Impact:** cut/merge of such a file fails instead of writing wrong values. The cost is that one broken conversion then blocks the cut of the whole file, as the converter already does. **This is a decision for the user**; no public API change.
- **Test:** the two cases above for cut and merge; assert the error kind equals the one `Mdf::read` gives. Risk: low.

## DUP2-2 `Mdf` reads wrong VLSD entries where `MdfIndex` refuses the file
- **Severity:** high (wrong data without an error, malformed or unusual input only) · **Effort:** S · **Evidence:** reproduced
- **Where:** `src/parsing/record_stream.rs:553` `VlsdStream::new` ignores `DataListBlock::offsets`; the second walker of the same chain, `src/index/build.rs:784`, checks them against the running length and refuses a mismatch. Breaks "`Mdf` and `MdfIndex` must give identical results". Not documented as a difference.
- **Reproduction:** `##DL` with two `##SD` blocks of 18 bytes; the second declares virtual start 27 (a 9-byte gap) and the records' offsets follow the declared starts. Expected text0, text1, text2, text2:
```
Mdf       OK  ["text0", "text1", "text3", "text3"]
MdfIndex  ERR Unsupported("non-contiguous VLSD ##SD chain is unsupported: ... declares virtual start 27 but the running data-section sum is 18")
cut, merge, column: OK, outputs hold "text3" for record 2
```
  If only the declared offset is wrong and the records use the running length, `Mdf`, cut, merge and column return the right values and the index still refuses.
- **Fix:** the same check in `VlsdStream::new` (covers `Mdf`, cut, merge), with one shared function for both walkers, and in the VLSD use of `column.rs::collect_chain`.
- **Impact:** files whose `##DL` offsets are wrong but unused stop being readable through `Mdf`. The two cases cannot be told apart in general, so **this is a decision for the user**. The alternative, relaxing the index, makes both agree but both wrong in the gap case. No API change.
- **Test:** both files above through `Mdf`, `MdfIndex`, cut, column: all refuse. Risk: low to medium.

## DUP2-3 `to_column_oriented` refuses files the readers and cut accept
- **Severity:** medium (wrong error; a readable file cannot be converted) · **Effort:** S · **Evidence:** reproduced
- **Where:** `src/column.rs:1707-1750` `Copier::copy_inner`: any revisited block is a `ConversionChainCycle`, any link outside the file is an error, whichever link it is.
- **Reproduction:**
```
two linear ##CC that name each other in cc_cc_inverse:
  Mdf / MdfIndex / cut / merge  OK [5, 7, 9, 11]     column  ERR ConversionChainCycle { address: 1008 }
cn_si_source outside the file:
  Mdf / MdfIndex / cut / merge  OK                   column  ERR TooShortBuffer
default cc_ref outside the file:
  Mdf / MdfIndex / cut / merge  OK (same values)     column  ERR TooShortBuffer
```
  A and A⁻¹ pointing at each other is a natural reading of `cc_cc_inverse`; no reader follows that link.
- **Fix:** follow the readers' rules: a cycle through the inverse link (links[3] of a `##CC`) and links outside the file for sources, texts and nested references become NIL. A channel's own conversion outside the file and a `cc_ref` cycle stay errors. With DUP2-1 both copiers then have one policy.
- **Impact:** more files convert; no currently working conversion changes. Must keep: I/O errors stay errors (only "past the file's end" is dropped).
- **Test:** the three cases; output values equal the source's. Risk: low.

## DUP2-4 A deep conversion chain is reported as a cycle by the converter
- **Severity:** low · **Effort:** S · **Evidence:** reproduced
- **Where:** `src/column.rs:1725`: `depth > 64 || visiting.contains(..)` share one error; `copy.rs` has the same limit with the right kind.
- **Reproduction:** chain of 70 `##CC`: `Mdf`, `MdfIndex`, cut and merge give `ConversionChainTooDeep`, column gives `ConversionChainCycle { address: 1828 }`.
- **Fix:** separate `if`, `ConversionChainTooDeep { max_depth: 64 }`, one shared constant. Changes the error variant only. Do with DUP2-3. Risk: very low.

## DUP2-5 The bindings' step functions rebuild `gap_step` by hand
- **Severity:** low · **Effort:** S · **Evidence:** read
- **Where:** `src/wasm.rs` `conversion_step` and `read_window_step` repeat the `Object::new` / `set` / misses block that `gap_step` (`:216`) holds; the `RecordingRangeReader { store, misses: Vec::new(), whole_request }` literal occurs 11 times in `src/`.
- **Fix:** use `gap_step` in `conversion_step`; let `gap_step` take a closure that fills several keys for `read_window_step`; add `RecordingRangeReader::new(store, whole_request)`. About 50 lines less. The only visible change is the text of a "failed to build …" error that cannot occur in practice. Risk: low, `npm test` covers all steps.

## DUP2-6 `index/mod.rs` spells out a default `ChannelBlock`
- **Severity:** low · **Effort:** S · **Evidence:** read
- **Where:** `src/index/mod.rs:210-268`: `build_channel_block` (nine arguments) has one caller, which always passes `None, None`; the 26 other lines equal `ChannelBlock::default()` (`channel_block.rs:290`).
- **Fix:** `ChannelBlock { channel_type, data_type, bit_offset, byte_offset, bit_count, flags, pos_invalidation_bit, ..Default::default() }` in `to_decode_only_channel_block`. About 45 lines less, no behaviour change. Risk: none.

## DUP2-7 Channel kinds and flag bits are defined several times
- **Severity:** low · **Effort:** S · **Evidence:** read
- **Where:** "virtual" (`3 | 6`), "master" (`2 | 3`) and "VLSD" (`type 1 and data != 0`) are written out at over 15 places: `api/channel.rs:122,130,184,191`, `api/channel_group.rs:79,96`, `api/mdf.rs:68`, `copy.rs:174,178,346`, `decoder.rs:185,320`, `raw_channel.rs:44`, `record_decoder.rs:66,304,310`, `block_layout.rs:685`, `index/build.rs:108`, `index/mod.rs:174,180`, `column.rs:558,562`. The invalidation flag bits are defined in `decoder.rs:8`, `column.rs:106` and as a mask in `channel_block.rs:19`; `CN_FLAG_DEFAULT_X` in `column.rs:108` and `channel_block.rs:25`.
- **Fix:** `pub(crate) fn is_master / is_virtual / is_vlsd` on `ChannelBlock`, constants only in `channel_block.rs`. About 15 lines less, no behaviour change. **Leave out** the writer's `channel_type == 1` without the `data` test (`init.rs:407`, `data.rs:170,432,475`): there the link is not set yet. Risk: low.

## DUP2-8 `Walker` in `block_layout.rs` repeats the `BlockInfo` literal 20 times
- **Severity:** low · **Effort:** S · **Evidence:** read
- **Where:** `src/block_layout.rs`, 20 × `self.blocks.push(BlockInfo { offset, end_offset: offset.saturating_add(size), size, … })`; also `let links = …; let mut links = links;` (around `:637`).
- **Fix:** `fn push(&mut self, offset, size, block_type, description, links, extra)`. About 60 lines less. Risk: low (`tests/block_layout.rs`, golden file).

## DUP2-9 Smaller repeats worth one tidy-up commit
- **Severity:** low · **Effort:** S · **Evidence:** read. No behaviour change unless stated.
  - `decoder.rs:201-240, 409-450`: four copies of the float bit-fold; `bits_le` / `bits_be(slice, bit_offset, 64)` compute the same. About 8 lines; keep the aligned fast paths.
  - The "string or bytes" type match appears in `decoder.rs:336`, `byte_ranges.rs:121` and `common.rs:289`: one `DataType` helper, about 15 lines.
  - `byte_ranges.rs:27, 64` and `decode.rs:223` repeat `group_and_channel` (`lookup.rs:19`), about 20 lines. In `decode.rs` a bad *group* index would then say "Invalid group index" (unreachable by callers).
  - "file sources are not available on wasm32" is built at 4 places (`read.rs:439, 604, 1064`, `lookup.rs:348`).
  - `copy.rs:799, 806`: hand-rolled address checks; use `slice_at` / `bytes_from`. `out_last + 24` is a literal link offset, and `data.rs:508-513, 799-917` has 40, 56, 64, 80, 96, 100: name them beside `CN_DATA_LINK`.
  - `copy.rs:740`: use `..src_block` for the 10 fields copied one by one, about 10 lines (`formula` and the `resolved_*` fields are `None` after `from_bytes`).
  - `index/build.rs:143-145`: `check_blocks` tests each list's size, then `check_block_sizes` tests both together, which includes the first two. Only charge memory there; keep the size check for the VLSD caller.

## DUP2-10 Comments that contradict the code
- **Severity:** low · **Effort:** S · **Evidence:** read
  - `copy.rs:712`: "SourceBlock has no `to_bytes`"; it has one (`source_block.rs`). Correct the comment, but **keep the byte patching**: `to_bytes` always writes 3 links and 56 bytes, so a block with extra links or data would lose them.
  - `index/mod.rs`, above `url_scheme`: the first two doc lines ("A string is a [`Source`] …") describe `impl From<&str> for Source` further down.
  - `copy.rs` `copy_attachments_to_writer`: "[`reuse`]" links to a parameter, not an item.

## DUP2-11 Unused functions in the hidden modules
- **Severity:** low · **Effort:** S · **Evidence:** read (word search over `src tests examples benches`)
- **Where:** no use at all: `ChannelBlock::resolve_name` (`channel_block.rs:248`), `ConversionBlock::resolve_all_dependencies_via_reader` (`resolve.rs:231`), `resolve_formula_via_reader` (`resolve.rs:271`). Tests only: `ChannelGroupBlock::read_channels`, `resolve_all_dependencies`, `decode_channel_value_with_validity`.
- **Fix:** delete the first three (about 45 lines). `blocks` is `#[doc(hidden)]` but reachable, so an outside caller could break: do it with the next major release, or not at all.

## Considered and rejected
- **Merging the data-chain walkers** (`raw_data_group::storage`, `VlsdStream::new`, `extract_data_blocks_via_reader`, `extract_vlsd_data_blocks`, `column::collect_chain`): they differ in source (slice / probing reader), results and gap handling. Share the checks (DUP2-2), not the walk.
- **Merging `reader_walk` with `mdf_file`, or `column.rs`'s walk with either:** documented as separate; gap handling and unsorted groups differ.
- **One generic deep copier for `copy.rs` and `column.rs`:** one writes through `MdfWriter` from a slice, the other into a buffer through a reader. Aligning the policy (DUP2-1, 3, 4) gives the benefit; about 60 lines saved would not pay for the risk.
- **`values_window_url` using `window_read_bytes`:** its estimate ignores inflated sizes, but it fetches compressed bytes, inflates one block at a time and holds one channel. The shared function would also count the time group and switch to streaming earlier, a speed change. No failure found (read only, not measured).
- **`MdfReader::attachment_data` sharing code with `MdfIndex`'s:** about 5 lines; the missing bounds check only matters for a forged JSON index with a custom reader, which refuses the range itself.
- **A macro for the `PyMdf` / `PyMdfIndex` (about 90 lines) and wasm twin methods:** PyO3 and the stub generator need plain methods, and docstrings differ on purpose. They already are thin shells.
- **Sharing the `read` / `read_many` / `values` preamble (6 places):** three lines each; a helper would need lifetimes for no gain.
- **`decode_f64_from_record` through `decode_value_internal`:** 110 lines, but it is the hot path for unaligned types.
- **`for_each_run` on `RecordCarry`:** the borrowed fast path would be lost.
- **Splitting the 14 functions over 100 lines** (longest: `build_layout` 226, `reader_walk::walk` 196, `for_each_window_section` 190, `extract_data_blocks_via_reader` 181): noted by the first audit (ARCH-4); no bug found that a split would have prevented.
- **Replacing `from_le_bytes` in block parsers with a cursor type:** hundreds of lines touched in tested code for no behaviour gain.
- **Common re-export file for `js/src/index.ts` and `web.ts`:** about 35 identical lines, but two separate builds; a contract test covers the names.
- **De-duplicating test fixtures** (longest: 33 lines, `vlsd_multi_fragment_offset_read.rs:36` and `index_vlsd.rs:59`): move them to `tests/common` when next touched.

## Checked and fine
- Short linear `##CC` from old mf4-rs versions: cut, merge and column repair it equally (reproduced), despite two implementations.
- `##DL` with the equal-length flag and a wrong length for `##SD`: all five paths read the right values (reproduced).
- A chain of 30 conversions: copied by all, refused by all readers with the same error (reproduced).
- A conversion link to a `##TX`: every output stays unreadable with the same error, no wrong values (reproduced).
- Bindings: no lookup, window or conversion logic found in the parts of `python.rs` (700-1180) and `wasm.rs` (216-240, 480-1000) that were read. The rest of both files, most of `js/src`, the writer's `init.rs` / `io.rs` / `vlsd.rs` / `simple.rs` and `io/http.rs` were only scanned with the clone detector.
- `review/FINDINGS.md`, cited by `data.rs:421`, still exists.
