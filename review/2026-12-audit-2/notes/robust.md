# ROBUSTNESS findings (mf4-rs v6.0.0, 43ebfe7)

Reproduction crate: `$S/work/robust` (`$S` = /tmp/claude-0/s/021460768300/scratchpad). Setup, from that folder:
`export W=$PWD CARGO_TARGET_DIR=$PWD/target; mkdir -p b; cargo build --release --offline --features http --bins; ./target/release/bombs b; ./target/release/scale; ./target/release/small; ./target/release/big b/big.mf4`
(generated inputs were deleted to save space). `one <op> <file>` prints result, time and peak RSS. Limits used: `ulimit -v 5000000` unless noted.
All inputs are hostile/corrupt files; no crash was found on a well-formed file.

## ROB-1 A redirect to a URL without a host panics the caller — medium, S, reproduced
- Where: `src/io/http.rs:224-232` (`AgentBuilder`), panic inside `ureq-2.12.1/src/unit.rs:252` (`host_str().unwrap()`). ureq validates only the first URL, not redirect targets.
- Repro: `./target/release/http b/big.mf4 redirfile` (server answers `302`, `Location: file:///etc/passwd`):
  `thread 'main' panicked at .../ureq-2.12.1/src/unit.rs:252:10: called Option::unwrap() on a None value`.
  Hits every request made on the calling thread (`from_url`, `probe_size`, single reads); in Python this should surface as a `PanicException`, which `except Exception` does not catch (read, not run). In `read_ranges_parallel` the panic is caught by `join`.
- Direct URLs without a host (`file:///x`, `data:abc`, `""`) are fine (`Bad URL` error).
- Fix: `.redirects(0)` and follow up to 5 redirects in `http.rs`, checking that each target is http(s) with a host; or wrap the ureq call in `catch_unwind` and return `MdfError::http` (smaller, but still prints the panic message). Send the `Range` header again on each hop.
- Impact: none for working redirects; panic becomes `MdfError::Http`. No API change.
- Test: raw-TCP server like `http_retry_tests::serve` with that `Location`; assert `Err`. Also one ordinary relative and absolute redirect that must still work.

## ROB-2 Column conversion multiplies shared or overlapping data without a limit — medium, S/M, reproduced
Cut, merge and the index have budgets for this; `src/column.rs` only budgets data blocks shared *between data groups* (`:789`).
| Case | Input | Result |
|---|---|---|
| a. Many VLSD channels share one `##SD` (`column.rs:2003`, `sd_len`) | 2.0 MB, 5,000 channels, 1 MB `##SD` (`vlsd_many`) | 5.2 GB output in 2.2 s. `cut` of the same file: 0.96 MB |
| b. Many channels overlap the same record bytes | 0.5 / 1.7 MB, 2,000 / 8,000 channels × 128 KB (`ov2000`, `ov8000`) | 0.26 / 1.05 GB output, 0.26 / 1.0 GB RSS |
| c. Many `##DG`s share one long `##DL` (`column.rs:674`): the list is walked and kept per group, the budget is only checked after the whole walk | 2.4 MB, 50,000 blocks, 50 / 100 / 200 groups (`dl50`..) | 4.7 / 8.6 / 19.7 s, 121 / 236 / 465 MB. With 3,000 groups (3.5 MB, `dl_many_dgs`) not done after 60 s; extrapolated ~5 min and ~7 GB. `MdfIndex` refuses that file after 1.9 s |
- `to_column_oriented_bytes` allocates the full output up front (`set_size` → `resize`), so a and b abort the process there once the size exceeds memory (read, from `ColumnSink for Vec<u8>`).
- Fix: (c) charge a `CopyBudget` per collected `SrcBlock` inside the DG loop, or better, memoise `collect_data_blocks` by address (`Rc<[SrcBlock]>`) and then charge; (a) in `plan_output`, charge second and later uses of an `##SD` address to a `CopyBudget`, the rule `copy::groups` already uses; (b) charge the output bytes that exceed the source record's bytes (`Σ stored_len − samples`) × records to the same budget. Return the existing `Unsupported("… share more data blocks than can be copied …")`.
- Impact: only files whose copies exceed max(256 MiB, file size) are refused; normal files (each byte used about once) never charge anything. Bit-field channels that share bytes can charge a little: use the 1 GiB `for_metadata` floor, or scale the limit (e.g. 8 × file size), so that a legal file with many flags in one byte is not refused (N 1-bit channels in one byte legitimately store 8× the source). No API change.
- Test: the three generators in `tests/corrupt_files.rs`, plus a legal file with 8 one-bit channels per byte and > 256 MiB of data accounted (unit-test the budget function rather than writing it).

## ROB-3 `cut` and `merge` copy overlapping metadata blocks and attachments without a limit — medium, S, reproduced
- Where: `src/copy.rs:677` (`clone_nested`), `:853` (`copy_attachments_to_writer`). `column.rs` has the guard (`Copier::count`, "overlaps another one"); copy.rs deduplicates by address only.
- Repro: 4,000 chained `##AT` blocks 96 bytes apart, each claiming to reach the end of the file: 384 KB → 768 MB (`one cut b/at4000.mf4`, 3.2 s). The size is quadratic: 40,000 blocks (3.8 MB) means about 77 GB written and MD5-hashed (stopped at a 2 GB file limit). Names: 5,000 nested `##TX` (1.1 MB) → 301 MB, `cut` and `merge` alike.
- Fix: count the source bytes copied per input in `SourceFile`; refuse (or, for attachments, end the chain as for any broken block) once they exceed the file's length. Non-overlapping blocks can never exceed it because each address is copied once. The merge case needs one counter per input. Reserve the check for *source* lengths, not output lengths.
- Impact: only overlapping blocks are refused; no API change.
- Test: both generators, assert `Err` or an output no larger than about the input.

## ROB-4 Decoded text can exceed memory by any factor and aborts the process — medium, M, reproduced
- Where: `src/blocks/conversion/text.rs` (`resolved_text.clone()` per sample), `bitfield.rs` (`parts.join`), and VLSD entries (`record_decoder.rs` `decode_entry`; `index/decode.rs` `vlsd_samples`): many records may refer to one long text or one signal-data entry.
- Repro: `one read`:
  | File | Size | Result |
  |---|---|---|
  | `v2t_amplify` (1 MB text, 1 M one-byte records) | 2.1 MB | `memory allocation of 1048576 bytes failed`, abort (134) |
  | `vlsd_shared` (all 131,072 records point at one 1 MB entry) | 2.1 MB | same, `Mdf` and `MdfIndex` |
  | `bitfield` (10,000 references to a 1 KB text, 65,536 records) | 227 KB | `memory allocation of 10009999 bytes failed`, abort |
- `values()` on `v2t_amplify` returns only `NaN`s, yet copies the text for every sample: not finished after 20 s.
- `cut` already refuses overlapping VLSD entries; reads allow shared ones on purpose, so refusing sharing is not the fix.
- Fix: count text bytes per read in the decode loop, only the part above a small size (say 256 bytes per value, which a `DecodedValue` + allocation costs anyway within a factor), and return `Unsupported` ("… would decode to more than N bytes; read it in record windows") above max(1 GiB, 16 × file size). For `values()`: let `Sample for f64` skip building strings (a conversion result that is text is `NaN`).
- Impact: a read that would allocate more than that limit of long texts now errors instead of maybe succeeding on a large machine; windows still work, and the threshold must be documented. The `values()` part changes nothing observable. No signature change.
- Test: the three files with a small record count, budget injected as a parameter; `values` on `v2t_amplify` finishes in milliseconds.

## ROB-5 A hostile or damaged JSON index still aborts the process — medium, S, reproduced
`MdfIndex::validate` documents that it prevents "huge allocations during reads". Two gaps, both with an ordinary file source:
- a. `src/index/persist.rs:82-103`: a channel's `vlsd_data_blocks` are checked one by one, not as a list. Repeating one 4 MB `##SD` 2,000 times (115 KB JSON, 4.2 MB file): `vlsd_samples` joins the whole stream, `memory allocation of 8589942784 bytes failed`, abort. Group blocks have the check (`check_block_sizes`).
- b. `file_size: 0` means "unknown" and turns off the size checks *and* the source check (`src/io/mod.rs:569`, `expected != 0`). With it, `size: 2^50` on a data block "confirms" `record_count: 2^47` of a virtual channel: 795-byte JSON → `memory allocation of 8589934592 bytes failed`, abort. The fuzzer found the same with `file_size: i64::MAX` and a custom reader.
- Repro: `./target/release/js vlsd` and `./target/release/js virt`.
- Fix: (a) call `check_block_sizes` for each `vlsd_data_blocks` (range and local builds: the walk already refuses non-contiguous lists); (b) in `confirmed` return `false` when `file_size == 0`, and in `from_json` nothing else, because `an_unknown_file_size_checks_nothing` is a tested, intended behaviour.
- Impact: (a) only a list that repeats blocks is refused; use the lenient `size_in`, so truncated files still load. (b) an index without a file size can read at most 2^24 records of a virtual channel at once (error says to use windows); stored channels are unaffected. No API change.
- Test: both JSON edits above.

## ROB-6 Budgets trust the size a server claims — low, S, reproduced
- Where: `HttpRangeReader::probe_size` (`src/io/http.rs`) → `ElementBudget::new(file_size)`, `CopyBudget::new(file_size)`.
- Repro: `./target/release/http b/arrays.mf4 good hugetotal` under `ulimit -v 6000000`: a 124 KB file indexes fine from an honest server; with `Content-Range: bytes a-b/18446744073709551614` every budget is unlimited and the build aborts (`memory allocation of 4 bytes failed`).
- Needs a hostile server, hence low. (A sparse local file has the same effect but really has that size.)
- Fix: refuse totals above `MAX_CLAIMED_BYTES` (2^60) *and* cap what `file_size` adds to the metadata budgets, e.g. `min(file_size, 64 GiB)`; the free allowance for stored elements (`stored`) can stay.
- Impact: none for files up to 64 GiB; larger ones keep a 64 GiB budget. Test: `from_range_reader` with a lying `file_size`.

## ROB-7 Integer overflow in the index build: panic in debug builds, budget not charged in release — low, S, reproduced
- Where: `src/index/build.rs:263`, `conversion_budget.take(conversion.own_size() + bytes)`; `bytes` is saturated to `u64::MAX` when a referenced `##CC` claims a huge `block_len`.
- Repro: `cargo run --profile checked --bin ovf` → `panicked at src/index/build.rs:263:44: attempt to add with overflow`; `MdfIndex::from_bytes`/`from_file` panic in any build with overflow checks (default `cargo build`/`cargo test` of a user's program). Release returns `Ok`, the sum wraps to a small number.
- This was the only arithmetic panic the fuzzer found (34 hits in ~37,000 checked iterations).
- Fix: `saturating_add`. But then one corrupt conversion spends the whole budget and all later ones are left to be resolved on read. Better: charge only when `result.is_ok()` (a failed conversion is not stored), with `saturating_add`.
- Impact: none in results. Test: the `ovf` file; assert that a second, valid channel still has its conversion stored.

## ROB-8 `Mdf` silently drops a corrupt compressed block that the index reports — low, S, reproduced
- Where: `src/parsing/record_stream.rs:222` skips every block with `len() == 0`; for `##DZ` that length is only the header's claim (`dz_org_data_length`).
- Repro: `./target/release/df b/dz0.mf4` (a list of `##DT` 4 bytes, `##DZ` whose original length was overwritten with 0, `##DT` 4 bytes): `Mdf` returns 8 values without an error; both index builds fail with `##DZ block does not inflate: HasMoreOutput`. This breaks the "identical results" invariant and hides lost records.
- Fix: do not skip a `Zipped` section of claimed length 0 without inflating it once (a genuine empty one inflates to 0 bytes; cost is nil), or refuse at parse time a `##DZ` that claims 0 bytes but does not inflate to 0.
- Impact: such files now give an error in `Mdf`, cut and merge, as in the index. Test: `dz0` through `all_values`, plus a valid empty `##DZ`.

## ROB-9 The replacement of a private output file is world-readable while it is written — low, S, reproduced
- Where: `src/output_file.rs`, `TempFile::create_in` (default mode); the old file's mode is applied only after `write`.
- Repro: `./target/release/out`, step 1: replacing a `0600` output, the temporary file is seen as `{"600", "644"}` with data in it. If the process is killed meanwhile, the `644` leftover `.mf4-rs-<pid>-<n>.tmp` stays (read, not run).
- Fix: on Unix create it with `OpenOptionsExt::mode(0o600)` when an existing file is replaced, and keep the final `set_permissions`. For a new output keep the default mode, so that umask applies.
- Impact: none on the result. Test: check the mode inside the `write` closure.

## ROB-10 `MdfIndex::save` destroys the old index when writing fails — low, S, reproduced
- Where: `src/index/persist.rs:13` (`std::fs::write`), the only file output of the reader side that does not use `output_file::replace_file`.
- Repro: `./target/release/out`, step 5: with a full disk (simulated by a file-size limit) `save` over an existing index errors, and `load` then fails: `JSON error: EOF while parsing an object at line 6 column 6`.
- Fix: `replace_file(path, &[], |mut f| f.write_all(..))`. Impact: atomic replacement; the inode changes and hard links to the old index are no longer updated. No API change. Test: as step 5 or a failing directory.

## ROB-11 Work per record grows with the conversion's size — low, S/M, measured
- Value-to-text searches its keys linearly per sample (`text.rs:77`); range tables likewise. 1 M samples: 1,000 keys 0.85 s, 5,000 keys 4.1 s (a plausible trouble-code table), 65,000 keys not done after 15 s.
- Formulas: an 8 KB formula × 131,072 records = 7.6 s, 32 KB = 28 s; time is formula length × records, and `eval_formula` hashes the whole text twice per sample (`linear.rs`).
- `column.rs:1258` (`count_unstored_records`) is quadratic in groups without data: 15,000 groups 0.58 s, 30,000 groups 4.2 s, 60,000 (22 MB) over 12 s. A map from master address to the largest user is enough.
- Fix: build a sorted or hashed key lookup once per read (first match wins, `NaN` never matches, `-0.0 == 0.0`; fall back to the scan when the keys are unordered), hold the parsed formula in the decoder. Impact: speed only. Test: random tables, compared with the linear scan.

## ROB-12 A server that answers a range with fewer bytes makes reads fail — low, S, reproduced
- Where: `http_get_range_once` (`src/io/http.rs`). A `206` whose `Content-Range` states a shorter span is valid HTTP (a server may limit how much it sends), but gives `Buffer too small … need at least 3201032 bytes, got 66544`.
- Repro: `./target/release/http b/big.mf4 cap64k` (64 KB per answer). `from_url` works, `read` fails.
- Fix: when `Content-Range` says `end < want_end` and the end is not the end of the resource, request the rest in a loop (progress of ≥ 1 byte each time). Impact: such servers work; nothing else changes. Test: that server mode.

## Noted, not findings
- `Mdf::from_url` reads a body of any length: an endless response fills memory (11 s to a 3 GB limit; it then returned an `out of memory` I/O error). It is the documented "download in full". An optional size limit would be a feature.
- `##DZ` ratio: 2.6 MB of compressed `##SD` (40 × 64 MB of zeros) takes 2.6 GB and 5–8 s to read, in `Mdf` and the index. All fragments of a VLSD stream stay inflated for the read. Inherent to 1000:1 deflate and random access; dropping fragments behind a sequential pass would halve memory for large real files.
- A 4 KB file can use 512 MB (2^24 unbacked virtual records) and 124 KB about 1.3 GB (2^20 array elements): the documented limits.
- `Mdf` and range-built indexes differ on some corrupt equal-length lists, because the build derives fragments without reading headers: documented in `index.md`.

## Checked and fine
- Structure-aware fuzzing (links, lengths, link counts, ids, flags, counts, truncation) from 9 seeds (`##DT`, `##DL`, `##HL`/`##DZ` plain and transposed, `##LD` + `##DI` compressed, VLSD over mixed `##SD`/`##DZ`, `##CA`, big-endian, bit offsets, all conversion kinds nested, virtual channels, attachments, column-oriented with remote masters, unsorted). About 37,000 iterations with overflow checks and debug assertions, 9,100 plain release; `Mdf`, both index builds, layout, all reads and windows, JSON round trip, column; cut, merge and column to a file on every 4th. No abort, slowest case 0.3 s, only panic ROB-7.
- JSON index mutation, 23,000 iterations with overflow checks: no panic; only ROB-5.
- Stack depth: formulas with 10^6 levels (unit test), conversion chains, 200,000 nested `##CN` compositions (`open`, layout, column).
- Formula text shared by 20,000 references or 5,000 channels: limited by the 64 MiB / budget rules (136 / 527 MB peak).
- 400,000 one-byte blocks under one 400,000-byte record: `Mdf` 69 ms, index 53 ms, column 2.5 s. 20,000 unsorted groups: 0.17 s. 50,000 groups of one name, 60,000 virtual groups in `Mdf`/index: under 1 s.
- `parallel.rs`: a panic in a part reaches the caller and resets the flag (tested), locks ignore poisoning, no nested splits, at most 8 threads, falls back when threads cannot start. `Shared::get` holds a slot lock while making a value; no `make` closure in `api/mdf.rs` or `index/read.rs` takes another slot, so no deadlock.
- `mapping.rs`: two `unsafe` calls, contract documented; the kept mapping compares device, inode, size, mtime, ctime.
- `output_file.rs`: output = input, hard link, symbolic link (stays a link), link loop, directory, missing directory, trailing slash, empty path, `/dev/null`, `/dev/full`; a failure midway in cut, merge and column keeps the old file and leaves no temporary file.
- HTTP: 503 with `Retry-After` (4 attempts, 3 s), short body (retried, then error), redirect loop (error after 5), server ignoring `Range` (error, never wrong bytes), replaced file (error), `206` without `Content-Range` and wrong bytes (caught by the block header check in the tested read; bytes without a header cannot be checked).
