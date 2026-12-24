# RESOURCE EFFICIENCY (RES), commit 43ebfe7

Counts, not times: release builds with a counting global allocator, a counting `ByteRangeReader` and a loopback HTTP range server
that counts requests and bytes. Harness: `/tmp/claude-0/s/021460768300/scratchpad/work/res` (`src/lib.rs`, `src/bin/{meta,data,big,url,scale,hwm}.rs`;
run `target/release/<bin> tmp`). Prototype of the fixes: `work/res/proto/src`, built against the same programs in `work/res/p2`.
Test records: time + 8 f64 (72 B); "DZ" = the same file with every data block deflated.

## RES-1 Reading several channels of one group fetches and inflates the group once per channel
- Severity medium (high cost for remote and compressed files), effort M, **measured**
- Where: `src/index/read.rs:648` (`read_many_at`) and `:680` (`read_one_at`): values and time axis are two separate passes of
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

## RES-4 Inflating a block allocates about 3.3 times its size
- Severity low, effort S, **measured**
- Where: `src/blocks/dz_block.rs:216`: `decompress_to_vec_zlib_with_limit` starts small and doubles; then `Arc::from(Vec)` copies the result, and `remember` copies the compressed bytes.
- `Mdf::values` on 144 MB in DZ blocks allocates 478 MB (16 MB of it the result); 72 MB: 254 MB.
- Fix: the declared length is untrusted, so check it against `data.len() * MAX_DEFLATE_RATIO` (constant exists), allocate once and inflate into the buffer with `miniz_oxide::inflate::decompress_slice_iter_to_slice`.
- Impact: same data; the wording of the error for a block that does not inflate can change. Test: `tests/compression.rs` plus a forged huge `org_data_length`.
