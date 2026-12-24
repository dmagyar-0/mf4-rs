# RESOURCE EFFICIENCY (RES), commit 43ebfe7

Counts, not times: release builds with a counting global allocator, a counting `ByteRangeReader` and a loopback HTTP range server
that counts requests and bytes. Harness: `/tmp/claude-0/s/021460768300/scratchpad/work/res` (`src/lib.rs`, `src/bin/{meta,data,big,url,scale,hwm}.rs`;
run `target/release/<bin> tmp`). Prototype of the fixes: `work/res/proto/src`, built against the same programs in `work/res/p2`.
Test records: time + 8 f64 (72 B); "DZ" = the same file with every data block deflated.

The prototype holds RES-1 (index side), RES-2, RES-3 and RES-4. With it, these test files pass (87 tests): compression, corrupt_files, index_split_records, index_window,
list_data, raw_read, read_many, read_path_regressions. The rest of the suite was not run against it. It is a proof of concept, not a patch to merge.

## RES-1 Reading several channels of one group fetches and inflates the group once per channel
- Severity medium (high cost for remote and compressed files), effort M, **measured**
- Where: `src/index/read.rs:666` (`read_many_at`) and `:695` (`read_one_at`): values and time axis are two separate passes of
  `for_each_whole_records`; `ChunkedUrlReader` (`read.rs:52`) keeps nothing it downloads. `Mdf::read_many` / `read_located` (`src/api/mdf.rs`) do the same per channel.
- Row-oriented files hold all channels of a group in the same bytes, so every channel, and the time axis, needs the same blocks.

| Call | Fetched / inflated | Needed |
|---|---|---|
| `MdfIndex::read` over URL, 302 MB group (> 256 MiB batch limit) | 74 requests, **604.8 MB** downloaded | 302.4 MB |
| `read_many` of 4 over URL, same file | 186 requests, **1,512 MB** downloaded | 302.4 MB |
| `MdfReader::read`, 24 MB group | 48.0 MB (2x) | 24.0 MB |
| `MdfReader::read_many` of 8, same group | 17 requests, 216 MB (9x) | 24.0 MB |
| `Mdf::read_many` of 8, 144 MB in DZ blocks | 4,817 MB allocated | one `Mdf::values`: 478 MB |

  Below 256 MiB a URL read downloads the group once (checked: 21.6 MB for a 21.6 MB file), but still copies it out of the fragment store once per
  channel (`RecordingRangeReader` does not override `read_range_cow`): 288 MB allocated for `read_many` of 4.
- Reproduce: `target/release/url tmp` (second block), `target/release/big tmp`.
- Fix: for `Window::All`, collect the targets (and the local master) of a group that are plain fixed-length columns, and feed each run to all their
  decoders in one `for_each_whole_records` pass. Use it for every non-probing reader, and in both `Mdf` and `MdfIndex` when the group has `##DZ` blocks. Plain memory-mapped files
  gain nothing and should keep the per-channel parallel path. Lend from `RecordingRangeReader` when one fragment covers the request.
- Impact: same results, no API change. Which channel's error is reported first can change when several fail: on an error, fall back to the present per-channel loop.
- Test: counting reader; `read` and `read_many(8)` fetch no byte range twice.

- Prototype (index side only): URL `read` 302.4 MB in 37 requests, `read_many` of 4 302.5 MB in 38 requests (7,748 → 2,114 MB allocated); `MdfReader::read` 24.0 MB;
  `read_many` of 8 24.0 MB in 9 requests. Not prototyped: `Mdf`, the file source of `MdfIndex` (both still inflate per channel) and VLSD channels, whose time axis still costs a second pass
  (`read("str0")`: 54.5 MB fetched for 30.5 MB).
- The lending part was also prototyped and gained nothing for groups over 8 MiB, because the download is split into 8 MiB fragments; to help, the fragments of one span must be joined on arrival.

## RES-2 `CachingRangeReader` re-downloads the last chunk for every read when the size is unknown
- Severity medium, effort S, **measured**
- Where: `src/io/mod.rs`, `ensure_chunks`: a whole-chunk read past the end fails; unless the error is `TooShortBuffer`, the retry covers only chunk start to the end of the
  current request, so the next metadata read a few bytes further starts again from the chunk start. `MdfIndex::from_range_reader(reader, file_size)`
  knows the size but does not pass it on; `from_url` does (`set_known_size`), so only callers with their own reader (S3, zip, database) are hit. The docs of
  `from_range_reader` and `MdfReader` recommend exactly this wrapper.
- Bytes served by a reader that refuses ranges past the end with another error (failed attempts not counted):

| File | Requests | Bytes | With `set_known_size` |
|---|---|---|---|
| 832 KB, 500 groups x 6 channels | 11,003 | **4,581 MB** | 1 request, 0.83 MB |
| 1.28 MB, 5,000 channels | 1,904 | 146 MB | 2 requests, 1.28 MB |
| 2.56 MB, 10,000 channels | 3,800 | 579 MB | 3 requests, 2.56 MB |

  Growth is quadratic in the metadata of the last 1 MiB chunk. Reproduce: `target/release/meta tmp`, lines "range build, caching".
- Fix: add a provided method to the trait, e.g. `fn size_hint(&mut self, size: u64) {}`; `from_range_reader` calls it, `CachingRangeReader` sets `known_size` if unset, `BoundedReader` forwards it.
- Impact: an additive trait method (minor for semver-checks, not breaking); results unchanged. Without the API addition: document `set_known_size` in both places.
- Test: count requests of a strict reader behind the cache: at most `ceil(size / chunk) + 1`.

- Prototype (`size_hint`): 1, 2 and 3 requests for the files above, each byte once.

## RES-3 A time window on compressed data loads blocks once per probed record
- Severity medium, effort S/M, **measured**
- Where: `types::search_time_window` (`src/types.rs:556`) probes 16 records per bound and round, and both bounds probe the same positions in the first rounds although
  `seen` already holds the values; each probe of a `##DZ` block fetches (reader) and inflates the whole block. The 8-block cache per thread (`dz_block.rs:232`)
  is smaller than the 16 blocks of a round, so on files over 8 blocks the second bound inflates them all again.

| 50-record window | Requests | Bytes fetched | Distinct bytes | Allocated by `MdfIndex` on a local file |
|---|---|---|---|---|
| 9 DZ blocks (16.6 MB) | 143 | 278 MB | 16.6 MB | 243 MB |
| 18 DZ blocks (34.7 MB) | 159 | 333 MB | 32.2 MB | 507 MB |
| 35 DZ blocks (71.0 MB) | 164 | **347 MB** | 37.3 MB | 479 MB |
| 35 plain blocks (144 MB) | 326 | 22.8 KB | 13.5 KB | 0.03 MB |

  The URL path fetches each block once (32 MB for the 18-block file) but repeats the inflation every round: 1,796 MB allocated for 50 samples. `cut` of the same window: 464 MB allocated.
  The local cache also compares and stores the compressed bytes of each block for every probe.
- Fix: (1) look a probed record up in `seen` before probing; (2) keep the last fetched compressed block for the length of one search and window read.
  A smaller fan-out for compressed groups would lower the distinct bytes too, but changes which records the "not monotonic" check sees, so it must be the same in `Mdf` and `MdfIndex`: optional.
- Impact: (1) and (2) none: same probes, same check, same errors.
- Test: counting reader on a DZ file: no range fetched more than once or twice for a time window.

- Prototype of (1) + (2), with RES-4 included: 35 DZ blocks: 164 → 22 requests, 347 → 45.8 MB fetched; local index 479 → 266 MB allocated; 6-block file: 137 → 9 requests, 237 → 15.6 MB.
  Plain 35 blocks: 326 → 295 requests. Windowed `read_many` through a custom reader needs (2) in `read_many_at` as well (not done: still 104 requests, 165 MB on the 6-block file).

## RES-4 Inflating a block allocates about 3.3 times its size
- Severity low, effort S, **measured**
- Where: `src/blocks/dz_block.rs:216`: `decompress_to_vec_zlib_with_limit` starts small and doubles; then `Arc::from(Vec)` copies the result, and `remember` copies the compressed bytes.
- `Mdf::values` on 144 MB in DZ blocks allocates 478 MB (16 MB of it the result); 72 MB: 254 MB.
- Fix: the declared length is untrusted, so check it against `data.len() * MAX_DEFLATE_RATIO` (constant exists), allocate once and inflate into the buffer with `miniz_oxide::inflate::decompress_slice_iter_to_slice`.
- Impact: same data; the wording of the error for a block that does not inflate can change. Test: `tests/compression.rs` plus a forged huge `org_data_length`.
- Prototype: `Mdf::values` 478 → 375 MB; `read_many` of 8 4,817 → 3,887 MB. What is left is the `Arc::from` copy and the stored compressed bytes; peak memory hardly changes.

## RES-5 Cut and merge hold a string channel's whole output twice in memory
- Severity low, effort S, **measured**
- Where: `src/copy.rs`: `SignalCopy::out` is one growing `Vec<u8>` for the whole output signal stream, written at the end (`write_signal_stream`, line 305). Numeric data is streamed.

| Input (one string channel) | Signal data out | Merge peak | Cut peak |
|---|---|---|---|
| 9.6 MB, numbers only | - | 1.07 MB (constant) | 1.09 MB (constant) |
| 6.8 MB | 6.4 MB merge / 3.2 MB cut | 16.0 MB | 9.4 MB |
| 13.7 MB | 13.0 / 6.5 MB | 29.4 MB | 16.0 MB |
| 27.5 MB | 26.2 / 13.1 MB | **56.1 MB** | 29.4 MB |

  So merging two files with 1 GB of string or bus payload each needs about 4 GB. Reproduce: `target/release/scale tmp`.
- Fix: collect the output in 4 MiB pieces cut at entry boundaries, as `write_signal_stream` cuts it (same output bytes, no doubling: peak about 1x). Writing full `##SD` blocks between the `##DT` blocks would make memory constant
  but changes the block order in the file; do that only if large payloads matter. `MdfWriter` buffers string data the same way, which its docs state.
- Impact: none for the first option. Test: extend `tests/vlsd_memory.rs`. Not prototyped.

## RES-6 `from_bytes` and `from_url` of `Mdf` hold the file twice on native targets
- Severity low, effort S, **measured**
- Where: `src/parsing/mdf_file.rs`, `parse_from_bytes`: copies the owned `Vec` into an anonymous mapping while the `Vec` is still alive. `MdfIndex::from_bytes` goes through it too.
- 140.6 MB file (kB, `VmHWM`): 142,940 after reading the bytes, 283,436 after `Mdf::from_bytes`. Reproduce: `target/release/hwm <file>`. (BIND-8 is the wasm counterpart, a different copy.)
- Fix: hold `enum { Mapped(Mmap), Owned(Vec<u8>) }` with `Deref<Target = [u8]>`; the field is `pub(crate)` and the wasm build already keeps the `Vec`.
- Impact: none; `from_bytes` no longer needs a mapping. Test: existing `from_bytes` tests.

## RES-7 Saved index JSON is pretty-printed
- Severity low, effort S, **measured**
- Where: `src/index/persist.rs:28` (`to_string_pretty`). 10,000 channels: 7.70 MB pretty, 4.16 MB compact (-46 %), for a 2.56 MB file; 2,000 groups: 8.29 vs 4.53 MB. `save` also builds the whole string first.
- Fix: `serde_json::to_string`. Loading is unaffected both ways.
- Impact: whitespace of `save()` / `to_json()` output only, but visible to anyone who diffs or reads the files, so it is a choice for the maintainer.

## RES-8 `conversion()` over a URL downloads 1 MiB for one block
- Severity low, effort S, **measured**
- Where: `src/index/lookup.rs:353`: `CachingRangeReader::new` (1 MiB chunks, no known size); all read paths use 64 KiB chunks and `set_known_size`. Observed: 1 request, 1,048,576 bytes; near the file end the missing size also costs a refused request.
- Fix: use the same constructor as the read paths (`read.rs:1099`). Impact: none.

## Checked and fine
- **Growth is linear** (counts at N, 2N, 4N): `Mdf::from_file`, `groups`, `channel_names`, `group`, `file_layout`, index build (file and range), JSON save and load, column conversion, cut, merge and writing for 5,000 / 10,000 channels and
  500 / 1,000 / 2,000 groups; index build and `read_many` of 1,500 / 3,000 / 6,000 column-oriented signals.
  (`link_remote_masters` in `build.rs` scans groups linearly per link; no allocation, not measured in time.)
- **No metadata is cloned per read**: `values` / `read` of the last of 10,000 channels: 4 to 17 allocations.
- **Numeric reads**: `values` allocates 1.0x the result, `read` 1.0x its `Signal`; `read_many` decodes the shared axis once.
- **Windows on uncompressed data** read only what they need: 50 records of 144 MB: 22.8 KB by ranges, 17.8 KB over a URL (302 MB file); record windows: 2 ranges per channel. Time range: 3 requests, 192 bytes.
- **Writer**: `write_columns` and `write_columns_f64` of 16 / 32 / 64 MB: 4.2 to 9.3 MB peak (one or two 4 MiB blocks); `write_record` makes no allocation per record (0 beyond the caller's strings); 1.06 MB constant for numeric data; about 2.6 KB per channel. The writer has no compressed output to measure.
- **Numeric cut and merge**: constant 1.1 MB. Cut of 50 records of a compressed file: about 30 MB peak, constant.
- **Column conversion**: 13.6 MB peak for 9.6 MB, 29 MB for 30 MB in, below the documented 64 MB budget; larger files were not measured.
- **URL reads up to 256 MiB**: the group is downloaded once, however many channels are read. Index build over a URL: 3 requests.
- String reads through the index peak higher than through `Mdf` (43.0 vs 34.7 MB for 13.1 MB of signal data) because the signal stream is copied into one growing `Vec` (`decode.rs:320`); reserving its known length would remove most of it. Too small for a finding.
- Not covered: `##LD` files, wasm, instruction counts.
