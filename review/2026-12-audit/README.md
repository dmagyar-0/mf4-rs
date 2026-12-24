# Code audit, December 2026

34 findings on safety, best practices, duplication, architecture and speed, written so that a later session can turn them into tasks. The Status column says what has been fixed since; the text and line numbers describe the code as audited.

- **Audited:** v5.2.0, commit `3546d3f`, on 2026-12-22. Line numbers refer to that commit. `b70b9cd` (docs only) changed no Rust source, test, dependency or workflow, so they were still valid when this file was written.
- **How:** five reviewers, one per question, worked from the code and from scratch copies. The most serious claims were then run a second time, separately.

## For the next session

1. Take tasks in the order below, or pick any ID. Each finding stands alone unless it names another.
2. Search for the function name if a line number no longer matches.
3. Reproduce the bug first with the command given, then turn it into a regression test in `tests/`.
4. When a finding is done, change its `Status` to `done` with the PR number. If you decide against one, write `rejected` and why.
5. Follow `CLAUDE.md`: a change to the public API needs the contract files, all three languages and all three contract tests.

### Suggested order

| Step | Findings | Why |
|---|---|---|
| 1 | SAFE-1 | One call can destroy a user's file |
| 2 | SAFE-2, SAFE-3, DUP-1, then SAFE-4 | Corrupt files must return errors, not crash |
| 3 | PRAC-1, PRAC-2, PRAC-3, DUP-8 | Tests, lints and audit guard everything after this |
| 4 | DUP-2 with SPEED-1 | One change fixes merge's data loss and its speed |
| 5 | DUP-3, DUP-4 | Wrong results without an error |
| 6 | ARCH-2, then ARCH-1 | Move the readers out before splitting `index.rs` |
| 7 | SPEED-3 with DUP-5, then SPEED-4 and SPEED-2 | One shared decoder, then the paths built on it |

### Evidence levels

| Level | Meaning |
|---|---|
| **confirmed** | Run by a reviewer and run again separately with the same result |
| **reproduced** | Run by one reviewer |
| **measured** | Counted or timed by one reviewer |
| **read** | From reading the code only. Check it before acting on it |

Effort: S is small, M is medium, L is large.

### Files in this folder

| Path | Use |
|---|---|
| `repro/` | Standalone crate with the test programs (see [Reproducing](#reproducing)) |
| `scripts/` | Python scans for panicking calls, unused `pub` items and the module graph. Run from the repo root |
| `speed-prototype.patch` | Proof of concept behind the SPEED numbers. Applies to `3546d3f` with `git apply` |

## Outcome

All findings are resolved. The text below describes the code as it was audited. Measured on the same machine, the audited code and the fixed one in turn (minimum, ms):

| Case | Before | After |
|---|---|---|
| `Mdf::values`, 1M f64 / integer with linear conversion | 5.9 / 10.0 | 1.2 / 1.1 |
| `Mdf::read`, 1M f64 | 25.6 | 6.4 |
| `Mdf::read_many`, 4 channels of 1M | 133 | 8.2 |
| `Mdf::values`, 1M samples in transposed `##DZ` blocks | 235 | 55 |
| `MdfIndex::values`, each of 2,000 small channels | 54 | 5.8 |
| Cut 10% of 40 MB | 24.9 | 9.1 |
| Merge two 40 MB files | 871 | 64 |
| Write 8,000 channels / 2,000 groups | 259 / 648 | 20 / 19 |

What stays as it was, on purpose:

- A small file whose conversion or shared signal data really decodes to a huge result still needs that much memory.
- Truncating a mapped file from outside can still end the process. It is documented wherever a file is mapped.
- The metadata walkers (DUP-5) stay separate: they read in different ways, and `file_layout` is lenient by design.
- Cut and merge drop structure members, the header comment and the links of synchronisation channels (`cn_type` 4 and 5), as before.
- Cut and merge refuse more than 16,777,216 records that no stored data confirms, and shared metadata of more than 1 GiB (or the file's size, if larger).

## All findings

| ID | Severity | Effort | Evidence | Finding | Status |
|---|---|---|---|---|---|
| SAFE-1 | high | S | confirmed | `cut` onto its own input destroys the file | done |
| SAFE-2 | high | S | confirmed | A self-referencing conversion overflows the stack | done |
| SAFE-3 | high | S | confirmed | Corrupt addresses panic the parser | done |
| SAFE-4 | high | M | confirmed in part | Tiny files exhaust memory | done |
| SAFE-5 | high | S | confirmed | Safe functions hide the memory-map hazard | done |
| SAFE-6 | low | S | reproduced | Cut and merge trust the declared record size | done |
| PRAC-1 | high | S | read | Releases do not wait for the Rust tests | done |
| PRAC-2 | medium | M | confirmed | Six vulnerabilities in locked packages | done |
| PRAC-3 | medium | S | confirmed | No lint or format checks in CI | done |
| PRAC-4 | medium | M | confirmed | `nom` is unused, `meval` is outdated | done |
| PRAC-5 | low | M | measured | Thin docs and package metadata | done |
| DUP-1 | high | S | confirmed | `file_layout()` panics where `Mdf` returns an error | done |
| DUP-2 | high | M | confirmed | Merge loses data that cut keeps | done |
| DUP-3 | medium | M | confirmed | `Mdf` and `MdfIndex` disagree on a wrong record count | done |
| DUP-4 | medium | M | confirmed | Cut ignores some master channels | done |
| DUP-5 | medium | L | read | Two decode engines, four file walkers | done (decoder and small copies; the walkers differ on purpose) |
| DUP-6 | medium | M | read | Batch write functions are copy-pasted | done |
| DUP-7 | low | M | measured | Test helpers copied, benchmarks run as tests | done |
| DUP-8 | low | S | reproduced | Leftover file, field and public items | done |
| DUP-9 | low | S | read | Out-of-date documents | done |
| ARCH-1 | high | L | measured | `index.rs` does at least eight jobs | done |
| ARCH-2 | high | M | measured | Ten of 16 modules form a dependency cycle | done |
| ARCH-3 | medium | M | read | Too many internals are public | done |
| ARCH-4 | medium | M | measured | Long functions with literal link offsets | done (cut, merge and the offsets; 16 other functions stay over 100 lines) |
| ARCH-5 | medium | M | measured | One error variant covers too many failures | done |
| ARCH-6 | low | S | read | Some logic sits in the bindings | done |
| SPEED-1 | high | M | confirmed | Merge decodes and re-encodes every value | done |
| SPEED-2 | high | M | confirmed | Writing is quadratic in channels and groups | done |
| SPEED-3 | high | M | confirmed | Numeric reads repeat checks per value | done |
| SPEED-4 | medium | S | confirmed | Cut handles records one at a time | done |
| SPEED-5 | medium | M | measured | `read_many` uses one core | done |
| SPEED-6 | medium | M | measured | Compressed blocks unpack slowly | done |
| SPEED-7 | medium | S | measured | `write_record` repeats lookups per record | done |
| SPEED-8 | low | M | measured | Small index reads carry a fixed cost | done |

---

## Safety

`src/` has exactly four `unsafe` blocks, all mapping files, and no `unsafe fn`, `unsafe impl`, `transmute` or raw pointers. The only other `unsafe` is a test allocator in `tests/vlsd_memory.rs:26`.

### SAFE-1: `cut` onto its own input destroys the file

- **Where:** `src/cut.rs:336-338` (`cut_mdf_by_time`; `cut_mdf_by_utc` delegates to it), `src/merge.rs:278-297`, `src/column.rs:267` (`same_file`)
- **Problem:** the input is mapped, then `MdfWriter::new(output)` truncates the same file. There is no guard and no warning in the docs.
- **Verified:**
  - `mmap_hazards cut`: 1,601,032 bytes became 448, and the call returned `Err`.
  - `mmap_hazards cutbig` (6.5 MB): the process died with SIGBUS (exit 135).
  - `mmap_hazards merge1` / `merge2`: merge has no guard either, but both same-path cases returned `Ok`, because samples are collected before the output is created. **SPEED-1 removes that accident, so add the guard first.**
  - `mmap_hazards column`: `to_column_oriented` refuses the same path. `colhard`: it misses a hard link, and the input ended at 0 bytes, because `canonicalize` compares paths, not inodes.
- **Fix:** write to a temporary file in the output directory and rename it on success. That covers symlinks and hard links for all three functions.

### SAFE-2: a self-referencing conversion overflows the stack

- **Where:** `src/api/channel.rs:192-197` (`resolved()`), `src/blocks/conversion/text.rs:84-88`. Same pattern, by reading only: `text.rs:160`, `bitfield.rs:93`
- **Problem:** cycle detection does return an error, but `resolved()` discards it and uses the unresolved block, which then recurses without limit. Callers cannot catch the abort.
- **Verified:** `panics self-ref` points a value-to-text default at its own `##CC` block. `Mdf::read` aborts with exit 134. The reviewer found it with a one-byte mutation.
- **Fix:** return the error, or carry a depth limit through the fallback path.

### SAFE-3: corrupt addresses panic the parser

- **Where:** `src/blocks/channel_block.rs:256-266` (on open) and `:237` (cut), `src/blocks/conversion/base.rs:374-379`, `src/merge.rs:102`, `:110`, `:113`
- **Problem:** `offset + 24` and `offset + len` use an address read from the file without a check. In release builds the sum wraps, passes the bounds check, and the slice panics.
- **Verified:** `panics` sets a conversion address to `u64::MAX`, and `Mdf::from_bytes` panics in release. Random mutation gave 97 panics in 40,000 files (debug) and at least 304 in 200,000 (release).
- **Fix:** one shared `slice_at(data, addr, len)` built on `checked_add` and `get`, used by every parser. Add regression tests and a `cargo-fuzz` target. `repro/src/bin/mutate.rs` is a starting point.

### SAFE-4: tiny files exhaust memory

- **Verified** (peak memory; "confirmed" cases were re-run under an 8 GB limit):

| Case | Where | Result | Evidence |
|---|---|---|---|
| Nested conversions sharing references | `conversion/base.rs` (`visited.remove` re-expands them) | Grows about 8× per level. 2,256 bytes used 3.0 GB; 2,672 bytes aborted. Index builds hit it on open | confirmed |
| Virtual channel with a forged record count | `src/api/channel.rs:150`, and "trust the group" in `src/index.rs` | 528 bytes requested over 8 GB and aborted, in `Mdf` and `MdfIndex` | confirmed |
| Array channels | `src/blocks/channel_array_block.rs:45` (cap is per channel, not per file) | 100 channels in 16 KB used 4.7 GB (`Mdf`) and 7.7 GB (index). Re-run with 20 channels: 0.9 and 1.5 GB | confirmed |
| Column conversion with forged lengths | `src/column.rs:206`, `:1529` | Requested over 1 TB and aborted | reproduced |

- **Reproduce:** `memory conv 10 mdf`, `memory virt 1000000000 mdf`, `memory arr 20 mdf`. Set `ulimit -v 8000000` first.
- **Fix:** a total budget or memoised blocks for conversions, a per-file array element cap, a configurable limit on virtual record counts, and lengths checked against the file size.

### SAFE-5: safe functions hide the memory-map hazard

- **Where:** `src/parsing/mdf_file.rs:55`, `src/index.rs:727`, `src/index.rs:4646`, `src/writer/mdf_writer/io.rs:26`
- **Problem:** nobody may truncate or change a file while it is mapped. None of the four blocks has a `SAFETY` comment, and `Mdf::from_file` says only "(memory-mapped)".
- **Verified:**
  - `mmap_hazards trunc` (truncate while open) and `rewrite` (`MdfWriter::new` on the open path): SIGBUS, exit 135.
  - `mmap_hazards mutate`: an outside write changed the values a live `Mdf` returned. That breaks the `&[u8]` guarantee, so it is formally undefined behaviour.
  - `mmap_hazards mmapfull`: the mmap writer checks bounds correctly and returns "mmap overflow".
- **Fix:** one audited helper with `SAFETY` comments; document the hazard on `from_file`, `set_source` and `new_mmap`; set `unsafe_code = "deny"` with an `allow` on the helper. `forbid` only works if mapping goes away. Mapping-free options exist: `Mdf::from_bytes`, and `FileRangeReader` for the index.

### SAFE-6: cut and merge trust the declared record size

- **Where:** `src/writer/mdf_writer/data.rs:393-394`, `:484-485`
- **Problem:** two buffers of up to 4 GB each are allocated from the declared size.
- **Verified:** aborted under a 6 GB memory limit. It did not abort without one.
- **Fix:** check the size against the stored data first.

---

## Best practices

### PRAC-1: releases do not wait for the Rust tests

- **Where:** `.github/workflows/tests.yml` (runs on `pull_request` and manual dispatch only), `.github/workflows/release.yml:115` (`bump-and-tag`), `:391` (`publish-crates`)
- **Problem:** a push to `main` publishes without `cargo test`. The npm job does run the js tests.
- **Not known:** branch-protection settings were not visible, and may cover part of this.
- **Fix:** make the tests a required job before `bump-and-tag`.

### PRAC-2: six vulnerabilities in locked packages

- **Verified:** `cargo audit` 0.23.0 on `Cargo.lock`, run twice on 2026-12-22. Advisories change, so run it again.

| Package | Locked | Advisories | Fixed in |
|---|---|---|---|
| pyo3 | 0.21.2 | RUSTSEC-2025-0020, RUSTSEC-2026-0177 | 0.29.0 (covers both) |
| serde_json | 1.0.150 | RUSTSEC-2026-0649, -0650, -0659 | 1.0.157 (covers all) |
| url (through ureq) | 2.5.8 | RUSTSEC-2026-0592 | 2.5.9 |

- **Warnings:** memmap2 0.9.10 (RUSTSEC-2026-0186, fixed in 0.9.11), anyhow 1.0.102 (-0190, 1.0.103) and rustix 1.1.4 (-0486, 1.1.6) are unsound; chrono 0.4.44 is unmaintained (-0543); pin-project-lite 0.2.17 is yanked.
- **Exposure:** looks limited. A search found no `serde_json::Value`, no map with `bool` keys and none of the affected memmap2 functions. The pyo3 and url paths were **not** traced. The lock file affects the Python and npm packages; Rust users resolve their own versions.
- **Fix:** `cargo update` for the patch releases (S). Upgrade pyo3, numpy and pyo3-stub-gen together (M). Add `cargo audit` or `cargo deny` to CI.

### PRAC-3: no lint or format checks in CI

- **Verified:**
  - `cargo fmt --check`: 1,555 differences.
  - `cargo clippy --all-targets`: fails on two `approx_constant` errors (`3.14` at `tests/cross_compatibility.rs:85` and `:94`). The library has 8 warnings by default.
  - With `http,pyo3`: 171 library warnings, mostly E0133 from pyo3 0.21 macros. The pyo3 upgrade will probably clear them (not tested).
- **Fix:** one commit that only formats, fix the two errors, then gate CI on `fmt --check` and `clippy -D warnings`. Land the formatting when few branches are open.

### PRAC-4: `nom` is unused, `meval` is outdated

- **Where:** `Cargo.toml`, and `README.md` under "Dependencies", which still lists `nom`
- **Verified:** no use of `nom` in `src`, `tests` or `examples`, and the crate compiles without it, with default and with `pyo3,wasm` features. Separately, `meval` 0.2 pulls in `nom` 1.2.4, and cargo warns that a future Rust version will reject it.
- **Fix:** remove `nom` now (S). Replace `meval` with a maintained or small in-house evaluator (M). Its cached parse is in `linear::eval_formula`.

### PRAC-5: thin docs and package metadata

- **Measured:** `cargo doc` gives 17 warnings, nearly all broken links. `missing_docs` flags 262 public items, 158 of them fields. 12 public types lack `Debug`, including `Channel`, `ChannelGroup` and `MdfReader`. Nothing uses `#[must_use]`.
- **Measured:** the crate ships 204 files (2.4 MiB, 606 KiB compressed), including `js/`, `review/` and `uv.lock`. This folder adds to that. There is no `rust-version`, `keywords`, `categories`, `include` or docs.rs section, so docs.rs should lack the `http` API.
- **Fix:** add the metadata with an `include` list first, then fill in the docs.

---

## Unused code and duplication

With all features on, only about 15 items are unused or used by tests alone. Literal cloning is about 770 of 16,400 code lines. The problem is parallel copies that have drifted apart.

### DUP-1: `file_layout()` panics where `Mdf` returns an error

- **Where:** `src/block_layout.rs:1200-1222` (`read_text_at`)
- **Problem:** a private copy of `read_string_block` with an unchecked `o + block_len`. It also ignores `##MD` text.
- **Verified:** `panics` and `drift` forge a channel-name `##TX` length. `file_layout()` panics at `:1217`; `Mdf` returns `TooShortBuffer` for the same bytes. Mutation also hits `:1208`. By reading, many more additions in the file are unchecked and would panic in debug builds.
- **Fix:** use `read_string_block(..).ok().flatten()`, and the helper from SAFE-3 elsewhere in the file.

### DUP-2: merge loses data that cut keeps

- **Where:** `src/merge.rs:128-161` (`vlsd_payload_to_value`), `:164-427`; compare `src/cut.rs:330-680`
- **Verified** with `drift`:

| Input | Cut | Merge |
|---|---|---|
| Group comment | kept | dropped |
| Channel flags, precision, raw min / max | kept | reset to 0 |
| Big-endian channel | copied | refused |
| Channel with a bit offset | copied | refused |
| Invalid UTF-8 in a string channel | bytes kept | replaced by the text `<Invalid UTF8>` |

- **Cause:** merge rebuilds channels field by field and re-encodes decoded values.
- **Fix:** move cut's channel, link and raw-record copying (about 100 shared lines) into a helper, use it in merge through `start_data_block_for_cg_raw`, and delete `vlsd_payload_to_value`. Do it together with SPEED-1. Not a breaking change.

### DUP-3: `Mdf` and `MdfIndex` disagree on a wrong record count

- **Where:** `src/index.rs:3152-3183`, `src/api/mdf.rs:349`
- **Verified** with `drift`, on a 10-record file whose `cg_cycle_count` is 0. Both return 10 values for a whole read, then:

| Call | `Mdf` | `MdfIndex` |
|---|---|---|
| Time window 2 to 4 s | 3 values | 0 values |
| Record window (2, 3) | 3 values | error |
| `time_range` | 0 to 9 | none |

- **Fix:** one rule for the effective record count (the index already has `stored_records`), plus a case in `tests/contract/scenario.json`. This breaks the CLAUDE.md rule that both give identical results.

### DUP-4: cut ignores some master channels

- **Where:** `src/cut.rs:571` (`time_idx`)
- **Problem:** it accepts only `channel_type == 2 && sync_type == 1`. The readers also accept virtual masters (type 3) and masters without a sync type.
- **Verified** with `drift`: for a 2 to 4 s window, reading gives 3 records, but cut returns `Ok` and keeps all 10. True for both kinds of master.
- **Fix:** use the readers' master test and support both, or refuse them with a clear error.

### DUP-5: two decode engines, four file walkers

- **Decoding:** `PreparedChannel` (`src/api/channel.rs:254-335`) and the index (`src/index.rs:3261-3385`, `:3592-3725`, `:5065-5210`) repeat about 250 to 300 lines. Whole-channel index reads have four variants (value or f64, reader or slice). No difference in decoded values was found.
- **Metadata walkers:** `src/parsing/mdf_file.rs:98`, `src/parsing/reader_walk.rs:136`, `src/column.rs:639`, `src/block_layout.rs:323`. The first two are largely justified, because one works over ranges. The last is lenient on purpose.
- **Data-block chains** are walked in five places: `raw_data_group.rs:122`, `record_stream.rs:440`, `index.rs:1895` and `:2277`, `column.rs:768-870`, `block_layout.rs:906`.
- **Conversion resolution** exists twice: `conversion/base.rs:318` (slice) and `:457` (reader).
- **Smaller copies:** `build_index` and `from_range_reader` (`index.rs:1608`, `:1757`) share about 60 lines. `SliceReader` (`column.rs:383`) equals `BorrowedSliceReader` (`index.rs:797`). `Copier` in `column.rs` and `cut::clone_block_to_writer` both deep-copy metadata, and by reading treat cyclic conversions differently.
- **Fix:** start with the small copies (S). Then build one record decoder (channel block, conversion, validity) fed by either source, together with SPEED-3. Benchmark it, because this is the hot path.

### DUP-6: batch write functions are copy-pasted

- **Where:** `src/writer/mdf_writer/data.rs:619-960`
- **Problem:** `write_records`, `_u64` and `_f64` share one loop, `write_columns_f64` is a special case of `write_columns`, and the two `start_data_block_*` functions share block opening. About 200 lines can go.
- **Fix:** one private generic `write_batch(encode_fn)`. Keep the public names; they are in the contract.

### DUP-7: test helpers copied, benchmarks run as tests

- **Measured:** about 1,660 of 12,700 test lines are clones, with no `tests/common/`. `raw_block` and `cn_data` exist 3 times, `tmp` / `temp_path` about 11, `u64_at` 5.
- **Measured:** four `tests/bench_*.rs` files (1,519 lines, 25 tests, none ignored) add about 27 s to each debug `cargo test`.
- **Fix:** add `tests/common/mod.rs`, and move the benchmarks to `benches/`.

### DUP-8: leftover file, field and public items

- **Remove now:** `src/parsing/mod.rs` (never compiled; the build passes without it), the field `Channel.raw_channel` (never read), and the stale `allow(dead_code)` attributes at `src/index.rs:5112-5229`. `.claude/rules/api.md` mentions the file, so update it too.
- **Deprecate, then remove in the next major version** (public, so removal is breaking): `ChannelBlock::apply_conversion_value`, `TextBlock::new_empty`, `CachingRangeReader::prefetch`.
- **Test or drop:** `new_mmap` and `set_record_template` are in the contract, but no test or example uses them.
- **Keep:** the `CA_FLAG_*` constants, and the items only tests use (`SignalDataBlock`, `dz_block::encode`, `SourceBlock::to_bytes`).
- **Verified:** narrowed modules to `pub(crate)` in a scratch copy and let rustc report dead code, with default and with `pyo3,wasm` features.

### DUP-9: out-of-date documents

- `review/FINDINGS.md` covers v2.0.0 and lists features as open that now exist (`##DZ`, `##FH`, `##CA`).
- `WASM_FEASIBILITY.md` is an early trial that says "no compression, no crypto", which is no longer true.
- `uv.lock` is a stub pinned to 0.1.0.
- `src/python.rs:2004` says merge inputs must be uncompressed, but merge reads `##DZ`. Regenerate the stubs after fixing it.
- `examples/wasm-smoke` overlaps `js/`. Keep `python_examples/`; the README links to it.
- **Already fixed** by `b70b9cd`: the wrong line count and module claims in `CLAUDE.md`.

---

## Architecture

### ARCH-1: `index.rs` does at least eight jobs

- **Measured:** 5,688 lines, 307 of them tests.
- **Fix:** a mechanical split with re-exports, so the public API does not change. Do ARCH-2 first. Tests move with their code.

| Submodule | Responsibility | Lines (about) |
|---|---|---|
| `io/readers.rs` | `ByteRangeReader`; file, mmap, slice and caching readers | 510 |
| `io/http.rs` | HTTP reader, agent, retries | 440 |
| `index/model.rs` | `MdfIndex`, serialized structs, `Source` | 490 |
| `index/build.rs` | Local and range builds, block and VLSD extraction | 850 |
| `index/persist.rs` | Save, load, JSON, validate | 100 |
| `index/lookup.rs` | Groups, channels, locate | 230 |
| `index/sections.rs` | Section and window iteration, inflation, joining | 600 |
| `index/decode.rs` | Value, f64 and VLSD decoding, slice paths | 790 |
| `index/read.rs` | Contract reads, URL batching, `MdfReader` | 1,150 |
| `index/byte_ranges.rs` | Byte ranges, plus `signal_ranges` from wasm | 190 |

### ARCH-2: ten of 16 modules form a dependency cycle

- **Measured:** `scripts/module_graph.py`. The cycle is `api, attachment, block_layout, blocks, error, fragments, index, parsing, signal, types`.
- **Cause:** `ByteRangeReader` lives in `index.rs:623`, so low layers import the top one: `blocks/common.rs:336`, `conversion/base.rs:449` and `:465`, `conversion/formula.rs:31`, `parsing/reader_walk.rs:36`, `parsing/source_info.rs:6`, `fragments.rs:15`, `attachment.rs:13`. `api/mdf.rs:5` and `:176` import readers from `index`, while `index.rs:8` imports `Mdf`.
- **Fix:** move the trait and readers to `src/io/`, and `IndexedAttachment` to `attachment.rs`. Keep re-exports in `index`. The simulation then leaves `api` with `index` (solved by moving the readers `api` uses) and `blocks, error, parsing, types`. For the second, moving `DecodedValue` down helps, and `error.rs:76` uses `types::GroupRef`.
- **Not a problem:** the reader types each have a distinct job. Only their location is wrong.

### ARCH-3: too many internals are public

- **Where:** `src/lib.rs`; `src/types.rs:21` (`ChannelInfo`) and `:219` (the only `#[non_exhaustive]`)
- **Problem:** `blocks`, `parsing`, `index` and `types` are public with mostly public fields. `MdfFile.mmap` exposes `memmap2::Mmap`. `8a27eb7`, released as minor version 5.2.0, added a public field to `ChannelInfo`, which breaks code that builds or fully matches it.
- **Also:** 43 of 47 Rust test files use `blocks::` or `parsing::` paths, often for types already exported at the root.
- **Fix, at the next major version:** `#[non_exhaustive]` on `MdfError` and the contract types, and hide the internals. Add `cargo-semver-checks` to CI now.

### ARCH-4: long functions with literal link offsets

- **Measured:** `cut_mdf_by_time` is 351 lines, `merge_files` 150, and 21 non-test functions exceed 100. Cut and merge patch links with literals such as `cn_pos + 56` in 15 places.
- **Fix:** a shared `clone_channel_links()` with named offsets. DUP-2 covers most of it.

### ARCH-5: one error variant covers too many failures

- **Measured:** `MdfError::BlockSerializationError` appears 230 times in `src`, 88 in `index.rs`. It also covers HTTP, TLS, JSON and read failures (`index.rs:1311`, `:1385`, `:2440`, `:2449`, `:5073`) as plain strings, so callers cannot match them or reach the source.
- **Also:** `src/index.rs:1639` prints a warning with `eprintln!` from library code.
- **Fix:** add variants such as `Http`, `Json`, `InvalidIndex` and `Unsupported` that keep the source. New variants break exhaustive matches until ARCH-3 adds `#[non_exhaustive]`. Check how `python.rs` and `js/src/errors.ts` map messages.

### ARCH-6: some logic sits in the bindings

- **Where:** `src/wasm.rs:477` (`signal_ranges` plans byte ranges, including remote masters and `##DI`), `src/wasm.rs:654` (selects deferred conversions, much like `src/index.rs:4070`), and record-type caches with length checks in `src/python.rs:1395` and `src/wasm.rs:1350`
- **Fix:** move these into `MdfIndex` and `MdfWriter`.

---

## Speed

**Conditions:** release build, 4 shared cores, files already in memory, so cold-disk gains will be smaller. The main file has 1M records of time + 4 f64 (40 MB). Numbers are medians of 3 to 21 repeats with before and after runs interleaved.

**Prototype:** `speed-prototype.patch` covers SPEED-1 to SPEED-4 and SPEED-7. All 338 default Rust tests passed with it. **Python, wasm and `http` were not tested.** It leaves unused-code warnings in merge. Use it as a guide, not as a finished change.

### Before and after

| Operation | Before | After | Second run |
|---|---|---|---|
| Merge 2 × 40 MB | 665 ms | 70 ms | about 640 → 77 ms |
| Merge with a string channel | 516 ms | 191 ms | |
| Write 2,000 groups × 100 records | 557 ms | 14 ms | 690 to 740 → 19 ms |
| Write 8,000 channels × 100 records | 204 ms | 17 ms | |
| Write 2,000 channels × 100 records | 14 ms | 7 ms | |
| `Mdf::values`, one f64 | 4.2 ms | 1.7 ms | 5.3 to 6.1 → 1.9 ms |
| `Mdf::values`, integer with linear conversion | 5.1 ms | 1.3 ms | |
| `Mdf::values`, all five channels | 32 ms | 18 ms | |
| `Mdf::read`, one f64 with time | 22 ms | 6.7 ms | |
| `Mdf::read_many`, four channels | 133 ms | 66 ms | |
| `MdfIndex::values`, one f64 | 2.4 ms | 1.9 ms | |
| `MdfIndex::values`, integer with linear conversion | 2.8 ms | 1.3 ms | |
| Cut, keeping 10% | 23 ms | 6 ms | 24 → 7 to 9 ms |
| Cut, keeping 90% | 60 ms | 25 ms | 65 → 17 to 19 ms |
| `write_record` loop, f64 | 106 ms | 76 ms | |
| `write_record` loop, string channel | 119 ms | 95 ms | |

A hand-written loop copying one f64 column takes 1.7 ms, so `Mdf::values` reaches that bound.

### Already fast

`write_columns` runs at about 1 GB/s. Opening takes 4 µs, a 1 s window 0.017 ms (`Mdf`) or 0.08 ms (`MdfIndex`), and `to_column_oriented` streams at about 550 MB/s. Fat LTO, thin LTO and one codegen unit gave no consistent speed gain; fat LTO made the benchmark binary 18% smaller.

### SPEED-1: merge decodes and re-encodes every value

- **Where:** `src/merge.rs:164` (`collect_groups`), `:408`
- **Problem:** both files are held as `Vec<Vec<DecodedValue>>`, with one `Vec` cloned per record. Copying raw records also cut peak benchmark memory from 657 to 349 MB.
- **Fix:** copy raw record runs and rewrite only VLSD offsets. Do it with DUP-2, and add the SAFE-1 guard first.
- **To decide:** the prototype keeps groups separate when their record sizes differ, and long string streams become split `##SD` + `##DL`.

### SPEED-2: writing is quadratic in channels and groups

- **Where:** `src/writer/mdf_writer/init.rs:109`, `:138`, `:374`; `data.rs:910`, `:1044`; `io.rs:176`
- **Problem:** each new block ID scans all existing IDs, each link patch seeks and so flushes the `BufWriter`, and each `write_columns` call allocates a zeroed 4 MB buffer.
- **Fix:** counters per ID prefix and buffers sized to the row count (S), then a buffered writer that patches in memory (M).

### SPEED-3: numeric reads repeat checks per value

- **Where:** `src/api/channel.rs:263`, `:304`, `:327`; `src/parsing/decoder.rs:192`; `src/index.rs:3642`; `src/parsing/record_stream.rs:269`
- **Fix:** choose the type once, then loop over whole record runs. Keep today's path for invalidation bits, odd bit widths and big-endian. Combine with DUP-5.

### SPEED-4: cut handles records one at a time

- **Where:** `src/cut.rs:577`
- **Fix:** decode the time axis per run and copy contiguous kept runs. This works for unordered time axes too. String channels gained nothing consistent. Small once SPEED-3 is done.

### SPEED-5: `read_many` uses one core

- **Where:** `read_many` in `src/api/mdf.rs`, `read_many_from_slice` in `src/index.rs`
- **Measured** with one caller thread per channel: five channels took 8 instead of 32 ms today, and 3.6 instead of 18 ms with SPEED-3. Inside `read_many`, 2 to 3 times is an **estimate**.
- **Fix:** split by channel with `std::thread::scope` above a size threshold. Not on wasm.

### SPEED-6: compressed blocks unpack slowly

- **Where:** `src/blocks/dz_block.rs:269`
- **Measured** alone, on 32 MB of transposed data: 124 ms in total, of which inflating is 65 and reordering about 58. Reordering in tiles of 512 rows took 19 ms. Four threads brought the total to 36 ms. `zlib-rs` improved inflating by only 14%. This is not in the prototype patch.
- **Fix:** tile the loop first (S), then inflate blocks in parallel (M).

### SPEED-7: `write_record` repeats lookups per record

- **Where:** `src/writer/mdf_writer/data.rs:201`, `:514`
- **Fix:** look the group up once, and skip the VLSD bookkeeping when unused. The string number in the table includes SPEED-2's writer.

### SPEED-8: small index reads carry a fixed cost

- **Where:** `src/index.rs:4625` (`map_source_file`), `src/api/channel_group.rs:101`
- **Measured** over 2,000 channels: `MdfIndex::values` costs about 18 µs per call, against about 2 µs per channel in `read_many`. `Mdf::values` costs about 5 µs.
- **Likely causes, not proven:** the file is reopened and mapped on every call, and `channels()` builds a full list each time. No fix was tried.
- **Fix:** cache the mapping (handle replaced files, see SAFE-5) and access one channel directly.

**Larger idea, estimate only:** `Signal` stores each number as `Option<DecodedValue>`. Typed storage would cut memory about 4 times, but breaks the public API.

---

## What is good and should stay

- 338 Rust tests pass by default and 357 with `http`. None is ignored.
- 47 `unwrap` / `expect` calls and one `assert!` outside tests. Those the reviewer read were guarded or cannot fail.
- One API contract with a golden file, checked in three languages. The bindings are mostly thin.
- One reader trait serves mmap, slices, HTTP, caches and the wasm gap loop.
- Shared logic where it is hard: `search_time_window`, `logical_group_members`, `RecordCarry`, `attachment::walk`.

## Not covered

- The Python and TypeScript test suites were not run.
- No automated semver check, Miri run or wasm size measurement.
- GitHub branch-protection settings were not visible.
- Cold-disk and network performance were not measured.

## Reproducing

Linux only. The programs write to `/tmp/mf4-audit/` and never touch the repository. Several are **meant to crash**.

```bash
cd review/2026-12-audit/repro
cargo build --release

cargo run --release --bin panics                 # SAFE-3, DUP-1, DUP-2 (comment)
cargo run --release --bin panics -- self-ref     # SAFE-2: exit 134
cargo run --release --bin drift                  # DUP-1 to DUP-4
cargo run --release --bin mmap_hazards -- cut    # SAFE-1, SAFE-5. Also: cutbig merge1 merge2
                                                 # column colhard trunc rewrite mutate mmapfull

# SAFE-4. Limit memory first. Arguments: conv|virt|arr <count> mdf|index
(ulimit -v 8000000; ./target/release/memory conv 10 mdf)

# Random mutation: seconds, tag, seed files. A tag starting with "r" tests reading only.
# Other tags also run cut, merge and column conversion, and may stop early on SAFE-4.
./target/release/mutate 15 r1 /tmp/mf4-audit/panics/a.mf4
# Run one crash file: read|layout|index|range|cut|merge|column|columnb
./target/release/open_one read /tmp/mf4-audit/self_ref.mf4

# Speed. The optional second argument filters by name. Needs about 250 MB in the folder.
mkdir -p /tmp/mf4-audit/bench
./target/release/bench /tmp/mf4-audit/bench "merge f64,cut f64"
```

To compare with the prototype, apply the patch to a second checkout of `3546d3f` and point the `mf4-rs` path in `repro/Cargo.toml` at it.

Other checks:

```bash
cargo fmt --check
cargo clippy --all-targets
cargo audit                                      # cargo install cargo-audit
python3 review/2026-12-audit/scripts/panicking_calls.py
python3 review/2026-12-audit/scripts/unused_pub_items.py   # candidates, check each by hand
python3 review/2026-12-audit/scripts/module_graph.py
```
