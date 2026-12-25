# REMOTE READS AND UNREAD CODE (REM), commit 43ebfe7
Scripts in `work/remote/js` (`t1`–`t4.cjs`, `srv.cjs`; Node 22 on a copy of the built package from `work/bind`, same `js/src`; local HTTP server) and `work/remote/rs` (Rust, feature `http`).

## REM-1 TypeScript: reading a cut-off or damaged file through `MdfIndex` freezes the process instead of failing
**Severity high (hang on plausible input) · effort S · reproduced, fix prototyped** · `js/src/mdf-index.ts`: `coalesceNeeded`, `#gapLoop`, `#fetchConversionRanges`, `#fetchBatchConversions`, `conversion`; `src/wasm.rs` `*Step` functions and `MdfIndex::missing_conversion_ranges` (`src/index/decode.rs`)

When a read needs bytes past the end of the file, wasm reports the range as "needed". `coalesceNeeded` clamps it to `size - offset`, i.e. to
0 or a negative length; `source.read` answers that with an empty array, `readExact` accepts it (`0 < 0` is false), and the same gap comes back.
This repeats 10,000 times, passing all fragments fetched so far into wasm each round. No request is sent, and nothing yields to timers, so timeouts cannot stop it.

Repro 1: a recording cut to 60 % (`make(1, 100000)`, 960,619 of 1,601,032 bytes), which the index is meant to open. `node t4.cjs ./dist cut.mf4 <window>`, `MdfIndex.fromBytes`:
```
{startRecord:0,recordCount:60000}  killed after 12 s     Rust (file and URL): error in 2-22 ms
{startTime:0,endTime:5}            killed after 12 s     (same for four more windows, and timeRange)
{startRecord:0,recordCount:90000}  stopped by hand after more than 3 min of CPU time, RSS 1.9 GB and growing
```
Same over `fromUrl` (`t3.cjs`). A window that needs only intact bytes works; whole-channel reads fail properly.
Repro 2: a channel whose conversion link points past the end of the file (17 KB file): `read`, windowed `values` and `conversion` each block for 16-18 s, then
"did not converge". `Mdf` and Rust report "Buffer too small" at once.

Fix: wrap the recorder in `BoundedReader { size: file_size }` (when `file_size > 0`) in the wasm step functions and `missing_conversion_ranges`, as `from_range_reader` already does
for the build; `is_gap` then treats it as a final error, and the message equals Rust's. Also make `#fetchAll` throw for a span with length <= 0, as `fetchInto` does.
Prototype (the check in `coalesceNeeded` only, `distfix/`): all eight cases above fail in 3-10 ms with a clear message.
Impact: only reads that fail anyway change (error in ms, other text). No API change.
Test: cut file + each window + `timeRange`, and a conversion link past the end, on `fromBytes` and a range source: must reject, with a count of steps/reads below 50.

## REM-2 A server that ignores `Range`: the Rust and Python index builds, then every read fails; TypeScript works
**Severity medium (parity) · effort S/M · reproduced** · `src/io/http.rs` `http_get_range_once`, `probe_size`; `src/index/build.rs` `from_url_with_chunk_size`

`python -m http.server` and many simple servers answer 200 with the whole file. TypeScript downloads the file once (up to 64 MiB) and carries on (documented in `js/README.md`). Rust:
```
17 KB file:   from_url OK (offset 0 is accepted), values -> "HTTP server ignored Range request (status 200) for offset 1008; refusing ..."
6.4 MB file:  from_url fails with the same message at offset 6291456     TypeScript: 400000 values
```
For files up to 1 MiB the problem shows only at the first read. Not mentioned in `docs/API.md`.
Fix, smallest: let `probe_size` report that the server answered 200, and make `from_url` fail there with "the server does not support range requests; use `Mdf::from_url`". Document the difference.
Larger: keep the whole body in the reader (same 64 MiB limit) as TypeScript does. The first changes only when the error appears (but an index of a small file, metadata only, could be built before: keep that by
warning in the docs instead if it matters); the second turns errors into results. Test: a server without `Range`, small and large file.

## REM-3 Addition to FLOW-8 (same-size replacement is read with the old index): it also holds over HTTP, where the server says so
**Severity low to medium (FLOW-8 says low; wrong data without an error) · effort M · reproduced** · `src/io/http.rs` (`expected_size`), `js/src/range-source.ts`, `#checkSourceSize`

Index of `a.mf4` (values from 0), then the URL serves `b.mf4` (same size, values from 5000) with a different `ETag`: `values("S0")[0]` = 5000 in TypeScript and in Rust, no error.
Fix for the HTTP part: keep the strong `ETag` of the first response and refuse a response with another one; skip the check when the header is absent (or hidden from a browser). `FetchRangeSource` can hold it itself.
In Rust each read makes a new `HttpRangeReader`, so the index must keep it next to `source` (not serialised). `If-Range` is unsuitable: it turns the answer into a full 200 download.
Risk: a balancer that gives different ETags for one file would make reads fail that work today. No API change.

## REM-4 TypeScript: concurrent reads from a server without `Range` download the whole file once per request
**Severity medium (cost) · effort S · measured** · `js/src/range-source.ts` `read` (`cachedBody` is set only after a download finished)

`fromUrl` is not affected (its size probe fills the cache). The recommended "ship the JSON" pattern is: `fromJson(json)` + `new FetchRangeSource(url)`, first call `readMany` of 8 channels on a 12.8 MB file:
8 requests, 102.6 MB transferred. Up to 16 at once, so a 64 MiB file can cost 1 GiB of traffic and memory.
Fix: when a 200 arrives, keep the promise of its download in the source; other requests that also get a 200 cancel their body and await that promise (clear it on failure).
Impact: fewer bytes, same results. Test: count the bytes served for the case above.

## REM-5 Error messages contain the full presigned URL, including its signature
**Severity low · effort S · reproduced** · `src/io/http.rs` (416 text, `transport` text from ureq, `Debug` of `HttpRangeReader`), `src/io/mod.rs` `check_resource_size`; `js/src/range-source.ts` ("sent nothing for")

`HTTP range 1001032..1001048 is past the end of http://…/f.mf4?X-Amz-Signature=SECRET (960619 bytes)`, and the same for "Connection refused" and the TypeScript stall error. (The API finding about I/O errors with paths already asks for URLs without their query in new messages; this is about the existing ones.) Presigned URLs are the documented way to read S3, GCS and Azure; these messages go to logs, where the URL gives access until it expires.
Fix: one helper per language that drops the query and user info before a URL is put into a message (build the transport message from `kind()` and `message()` instead of its `Display`; the attached `source` still prints the URL, so drop it or wrap it).
Impact: message text only. Test: no "SECRET" in the `Display`/`Debug` of the three errors.

## REM-6 TypeScript: a wrong URL is retried for 1.4 s
**Severity low · effort S · reproduced** · `js/src/range-source.ts` `request` (every `TypeError` counts as transient)

`fromUrl("/data/x.mf4")` ("Failed to parse URL") and `fromUrl("s3://b/x.mf4")` ("unknown scheme") take 1.4 s to fail; Rust refuses a bad URL at once, as its rule says.
Fix: before the first request with the default `fetch`, resolve the URL (`new URL(url, globalThis.location?.href)`) and refuse one that does not parse or has a scheme `fetch` cannot use. Do not check with a custom `fetchImpl`, which may accept anything.
Impact: same rejection, earlier.

## REM-7 TypeScript: `FileRangeSource` stays broken after a failed open
**Severity low · effort S · reproduced** · `js/src/file-range-source.ts` `handle`, `close`

The rejected promise is cached: after "ENOENT", creating the file does not help (`size()` still says ENOENT), and `close()` throws the same error, which in a `finally` hides the real one. Same pattern as BIND-7.
Fix: reset `handlePromise` when `open` fails; `close()` takes the promise out of the field first and ignores a failed open. Test: size() on a missing file, create it, size(), close().

## REM-8 Rust: a request that failed for good is repeated by the cache
**Severity low · effort S · reproduced** · `src/io/mod.rs` `CachingRangeReader::ensure_chunks`, arm `_ if requested_end > read_offset …`

Without a known size, *any* error of the chunk read, not only "past the end", leads to a second, shorter read. `read_range(0, 24)` through a 64 KiB cache: 403 → 2 requests; 503 → 8 requests and 2.8 s instead of 4 and 1.4 s.
`from_url` and URL reads set the size, but by reading, their chunk reads take the same arm. Errors keep their text.
Fix: skip the fallback for `MdfError::Http` with a `status` other than 416 and for transport errors. The fallback itself must stay for readers with their own end-of-file errors.
Test: count requests for 403 and 503.

## REM-9 TypeScript: a custom source that ends early makes the index build send 10,001 reads
**Severity low · effort S · reproduced** · `js/src/mdf-index.ts` `fromRangeSource` → `fetchInto` uses `source.read` directly

Reads elsewhere go through `readExact`. A source whose `size()` is larger than what it can deliver (stale size) gives "index build did not converge" after 10,001 reads. The three built-in sources check lengths themselves and are not affected.
Fix: use `readExact` in `fetchInto`. Impact: a source that returns *partial* data and more on the next call builds today (41 reads for a source limited to 1,000 bytes per call) and would be refused;
to keep it, throw only when a round added no new bytes (empty answer), which is enough here. Test: source of 500,000 bytes that reports more.

## REM-10 Time windows inside the intact part of a cut-off file fail
**Severity low · effort M · reproduced** · `src/types.rs` `search_time_window` via `MdfIndex::record_window_for_time`; claim in `.claude/rules/index.md` ("serves windows of the intact part")

File of REM-1: records 0-9 read fine; `time(0, 5)` (the first 500 records) fails in Rust ("need at least 1001048 bytes, got 960619"), because the search probes records past the end of the file. True for record windows only, so the rule is half right.
Fix: either say so in the rule and `docs/API.md`, or search only the records that lie in the file (`DataBlockInfo::size_in`). The latter would make `startTime: 900` return an empty window for a file that lost its end, which hides the damage: I would document it.

## Checked and fine
- **Caches:** `CachingRangeReader` chunk arithmetic, short last chunk, zero-length reads, bypass hits; no eviction exists (chunks live for one build or read). `FragmentStore` overlap search and stitching.
- **Rust HTTP:** `Content-Range` start/end checked, 206 with other bytes refused, 416 names the size, retries bounded, no `HEAD` used, so GET-presigned URLs work. No gzip support is compiled in, so no wrong decoding; per the fetch standard a `Range` request asks for `identity`.
- **TypeScript HTTP:** refused large downloads and a 403 with a 50 MB body do not keep Node running (exit after 0.1-0.15 s); stall timer covers headers, chunks and custom `fetch`; errors in one of several parallel requests reach the caller once, no unhandled rejection path found by reading.
- **Replaced file, other size:** refused by both, also when it changes during the build (first mismatch or "Buffer too small").
- **Concurrent reads on one TS index:** calls take `&self`, no state is kept between steps.
- **Numbers over 2^53:** offsets come from links checked against the file size; `Content-Range` totals must be safe integers.
- **Index build of 2,000 scattered groups over HTTP:** 360 sequential requests, 145 of 161 MB, because 64 KiB bridging and look-ahead swallow the 80 KB data blocks; this is the documented trade-off of `IndexBuildOptions`.
- **Not proven:** the build fetches all gaps of a round without the limit of 16 that `#fetchAll` has. I could not construct a file with many separate gaps in one round (the block chains are walked one at a time), so no finding.
- **Writer files read in full:** `io.rs` (`PatchWriter` buffer cases, `MmapWriter`), `vlsd.rs` (split at entry borders, virtual offsets), `simple.rs`; `attachment.rs` (cycle, bounds, ratio limit, MD5); Python `Signal` building and `to_series`: nothing beyond the WRI and BIND findings. `init.rs` was not read.
- Not tested: header forwarding on redirects (neither language lets a caller set headers; ROB-1 covers redirects), real browsers.
