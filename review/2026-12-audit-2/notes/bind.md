# BINDINGS findings (Python + TypeScript), commit 43ebfe7

Setup: repo copied to `$S/work/bind/repo`; Python 3 venv with a `maturin develop --release` build; `wasm-pack` from npm, node and web builds,
the packed npm tarball installed in a separate consumer project (`$S/work/bind/consumer`). Probes: `$S/work/bind/probe/*.py`, `consumer/*.mjs`.

Suites: Python 9/9 files pass (contract 11/11, asammdf interop 16/16, compression 1090 checks). TypeScript 80/80 pass, incl. the web build.

---
## BIND-1 `cut_mdf_by_utc` drops boundary records given as `datetime` or ISO string
**Severity high (wrong data, no error) · effort S · reproduced** · `src/python.rs:1953-1983` (`coerce_to_unix_ns`, both the datetime and the string branch)

`dt.timestamp()` is an f64 of epoch seconds: at 1.7e9 its step is ~238 ns, and `* 1e9` keeps that error. The bound lands up to ~120 ns
before or after the microsecond the caller gave, so the "inclusive on both ends" window can lose its first or last record.
`pandas.Timestamp` (a `datetime` subclass) also loses its nanoseconds.

Repro: file starting at 1_700_000_000 s, 2000 records 1 us apart; cut `[base+k us, base+(k+5) us]`, compared with `cut_mdf_by_time` at `k*1000/1e9`
(the value the Rust core would derive from exact nanoseconds):
```
utc cut 1  got [2,3,4,5]            exact bounds give [1,2,3,4,5,6]
utc cut 14 got [15,16,17,18,19]     exact bounds give [14,15,16,17,18,19]
bad 55 of 77 windows
```
This only bites when a record lies exactly on (within ~120 ns of) the bound: typical when the bound was taken from the data or lies on a round raster.

Fix: integer arithmetic. `delta = dt - datetime(1970,1,1,tzinfo=utc)`; `ns = (delta.days*86400 + delta.seconds)*10**9 + delta.microseconds*1000 + getattr(delta,'nanoseconds',0)`.
For numbers, try an integer (exact) before `f64`; a float stays as it is.
Impact: only windows that were wrong change. No API change. Test: the loop above, plus a `pd.Timestamp` with ns.

## BIND-2 `finalize()` with a data block still open succeeds and the records are gone
**Severity high (data loss, no error) · effort S · reproduced in Python and TypeScript** · core: `src/writer/mdf_writer/io.rs:339`; no guard in `python.rs` / `wasm.rs` either

```python
w.start_data_block(g); w.write_record(g,[1.]); w.finalize()      # no error
Mdf.from_file(q).groups[0].record_count  -> 0,  values("T") -> []
```
TypeScript, two `writeRecord` calls then `finalize()`: `recordCount 0`. `.claude/rules/writer.md:23` knows that `finalize()` only flushes, but
`docs/API.md` and the bindings' docstrings do not warn, and a forgotten `finish_data_block` is an easy mistake.

Fix (in core, so all languages agree): in `finalize`, finish every open block in a deterministic order, or refuse with
`InvalidArgument("data block of group … is still open; call finish_data_block first")`. Finishing is friendlier and keeps every call that works today working.
In Python `finalize` takes the writer before calling it, so with the refusing variant check first or the writer is lost.
Low-level users who start a DT block and patch it themselves should be checked (`open_dts` only holds blocks opened by `start_data_block*`).
Impact: such files now contain their records; correct callers see no change. API signature unchanged. Test: contract-level case in all three languages.
(Overlaps any writer-area review; the coordinator should merge.)

## BIND-3 TypeScript `dispose()` throws on the second call, though documented as safe
**Severity medium · effort S · reproduced** · `js/src/mdf.ts`, `js/src/mdf-index.ts`, `js/src/mdf-writer.ts` (`dispose`, doc: "Safe to call multiple times")

`m.dispose(); m.dispose()` -> `Error: null pointer passed to rust`, on `Mdf`, `MdfWriter` and `MdfIndex`. `dispose()` followed by
`[Symbol.dispose]()` does too, so `using m = …; m.dispose();` throws at scope exit, and cleanup in `finally` can mask the real error.
Using a disposed object gives the same unhelpful message (also when an index is disposed while a `read()` is pending: the promise rejects with it).

Fix: a private `#disposed` flag; return early in `dispose()`. Optionally throw "Mdf has been disposed" from a small `#live()` accessor.
Impact: an error becomes a no-op, as documented. Test: dispose twice, `using` + dispose, for all three classes.

## BIND-4 Long Python calls hold the GIL
**Severity medium · effort S · measured** · `src/python.rs`: `cut_mdf_by_time`, `cut_mdf_by_utc`, `merge_files`, `Mdf.from_file` / `from_bytes`, `MdfIndex.from_file` / `from_bytes`, `write_columns`

Heartbeat thread, 320 MB file (page cache warm; much longer on a slow disk or a network share):
```
cut_mdf_by_time   136 ms, longest stall of another thread 136 ms
cut_mdf_by_utc    292 ms, stall 293 ms
merge_files       273 ms, stall 274 ms
Mdf.from_bytes    413 ms, stall 410 ms   (a copy)
write_columns      77 ms, stall  78 ms   (64 MB batch)
to_column_oriented 654 ms, stall   6 ms   <- already detached
values 5M          60 ms, stall   5 ms   <- already detached
```
The rule file only promises reads, but these are the longest calls in the module; a server or GUI thread freezes for their duration.
Fix: `py.detach(|| …)` around cut (after coercing the bounds), merge, `from_file`, the `FileLayout` calls. Leave `write_columns` alone
(`MdfWriter` is not `Send`, and other threads could change the borrowed arrays meanwhile).
Impact: none on results or signatures (the `Python` token is not visible). Test: heartbeat thread during a cut, with a generous threshold.

## BIND-5 Using a Python `MdfWriter` from another thread panics with an uncatchable-by-`Exception` error
**Severity medium · effort M · reproduced** · `src/python.rs:1257` (`unsendable`)

Create the writer in one thread, use it in another (thread pool, `asyncio.to_thread`, a web handler):
```
panicked at pyo3 … PyMdfWriter is unsendable, but sent to another thread
PanicException  (mro: PanicException, BaseException)   -> `except Exception` / `except MdfException` miss it
RuntimeError: … is unsendable, but is being dropped on another thread     (then leaked: never flushed, file handle kept)
```
Nothing in the docs mentions the restriction. The cause is `file: Box<dyn WriteSeek>` without `Send` (`src/writer/mdf_writer/mod.rs:52`);
wasm needs a non-`Send` sink (`Rc`), and adding `+ Send` to the public `new_from_writer` would break Rust callers.
Fix: in the binding hold `Mutex<Option<FileWriter>>`, with `struct FileWriter(MdfWriter)` and a documented `unsafe impl Send`: it is only ever built by
`MdfWriter::new(path)`, whose sink owns a `File`. A safe alternative is an internal sink enum with a `Send` file variant. Minimum: document the restriction.
Impact: failing calls start to work. No API change. Test: create in a worker thread, write and finalize in the main one.
(Fix not prototyped.)

## BIND-6 TypeScript `attachmentData(index)` returns the wrong attachment for a bad index
**Severity medium (wrong data, no error) · effort S · reproduced** · `src/wasm.rs` `attachment_data`, `attachment_range`, `attachment_from_bytes` (`index: usize`); `js/src/mdf.ts`, `js/src/mdf-index.ts`

wasm-bindgen converts a `usize` with `>>> 0`. With 4 attachments, on both `Mdf` and `MdfIndex`:
```
attachmentData(NaN), (undefined), ("x"), (2**32) -> attachment 0
attachmentData(1.9), (2**32+1)                    -> attachment 1
attachmentData(-1) -> error naming index 4294967295
```
`NaN` passes the type checker (e.g. a failed `parseInt`; `findIndex` gives -1, which is at least refused). Python refuses all of these.
Fix: take `f64` in wasm and check it with the existing `f64_to_u64`, as `group_ref` and the windows do.
Impact: only invalid indices change, to an error. Test: the list above, both classes.

## BIND-7 `mf4-rs/web`: a failed `init()` can never be retried
**Severity medium · effort S · reproduced** · `js/src/web.ts` (`initPromise`)

The rejected promise is cached. A transient network failure while loading the `.wasm` leaves the page broken until reload:
```
1st init (rejecting input): network down
2nd init, with good bytes:  network down
```
Fix: `.catch(e => { initPromise = undefined; throw e; })`. Concurrent callers still share one attempt. No API change. Test: as above in `web.test.ts`.

## BIND-8 wasm keeps two copies of the file while opening it
**Severity medium (cost) · effort S · measured, fix prototyped** · `src/wasm.rs` `WasmMdf::new` / `from_bytes`, `WasmMdfIndex::from_bytes`

`data: &[u8]` (wasm-bindgen already copied it in) followed by `data.to_vec()`. wasm memory never shrinks, so the peak stays for the page's lifetime:
```
198 MB file            now       with `data: Vec<u8>` (moved, not copied)
Mdf.fromBytes          398 MB    200 MB
  then values("X")     398 MB    299 MB
MdfIndex.fromBytes     398 MB    200 MB
```
Fix: take `Vec<u8>` and move it. The generated JS signature does not change. Prototype built and run; the full npm test suite was not run on it.
`MdfWriter.finalize` also clones the whole output (`self.sink.borrow().get_ref().clone()`) and keeps the original until `dispose()`;
`std::mem::take` frees it at once. This does not lower the measured peak (529 MB both ways, set by the growing output buffer), so it is a tidy-up.
Related: a 2.05 GiB buffer fails with a bare `RuntimeError: unreachable` (wasm32 cannot allocate more than 2 GiB at once); 1.9 GiB opens.
A length check in `Mdf.fromBytes` / `MdfIndex.fromBytes` could say so and point to `MdfIndex.fromRangeSource`. Later calls still work after the trap.
Impact: memory only. Test: assert memory growth < 1.5x the file size in the web build test (its exports give `memory`).

## BIND-9 Python: an empty text channel or window comes back as `float64`, and `to_series()` changes index type
**Severity low · effort M · reproduced** · `src/python.rs` `PySignal::new` (`all_numeric` starts true), `to_series` (`timestamps.is_empty()`)

```
read("S").values.dtype                       object
read("S", start_time=100.).values.dtype      float64      (no records in the window)
to_series().index                            DatetimeIndex, but RangeIndex when there are 0 samples
```
`docs/API.md` promises an `object` array for text. An all-invalid text window hits the same code (all `NaN` instead of `None`; read from the code, not run).
Loops that `pd.concat` windows get mixed dtypes and indexes.
Fix: for `to_series`, build an empty `DatetimeIndex` when the values are empty too and the file has a start time. For the dtype, decide from the channel
(text/bytes data type without conversion, or a to-text conversion) rather than from the samples; put that decision in core, next to `Signal`.
Impact: dtype and index of *empty* (or all-invalid text) results change, so mention it in the release notes. Test: empty window of text and numeric channels.

## BIND-10 A bigint too large for a double: TypeScript writes `Infinity`, Python refuses
**Severity low · effort S · reproduced** · `src/wasm.rs` `record_value` (string -> `f64` parse)

`writeRecord(g,[10n**400n])` into a float channel reads back as `[Infinity]`; Python `10**400` -> `MdfException: … must be a number`.
`docs/API.md`: "Python and TypeScript accept and refuse exactly the same values". In a time channel the `Infinity` then breaks time windows.
Fix: map a non-finite parse result to `PlainValue::Other`. Impact: one absurd value is refused. Test: add to the coercion list for both.

## BIND-11 TypeScript `setStartTime` wraps out-of-range bigints
**Severity low · effort S · reproduced** · `src/wasm.rs` `set_start_time(abs_time_ns: u64)`

`setStartTime(-1n)` is accepted and reads back as `18446744073709551615n`; `2n**64n+5n` is accepted too. Python raises `OverflowError` for both.
Fix: range check in `MdfWriter.setStartTime` (JS) or take `js_sys::BigInt` + `u64::try_from`. Impact: only invalid input. Test: both values throw.

## BIND-12 Untyped JS arguments reach wasm unchecked
**Severity low (the type checker prevents it) · effort S · reproduced** · wrappers in `js/src/*.ts`

`mdf.channel(5)` and `writer.addChannelGroup(5)` -> `RuntimeError: memory access out of bounds`; `addAttachment("d", arrayBuffer)` silently stores 0 bytes and
`addAttachment("c", "hello")` five zero bytes; `Mdf.fromBytes(arrayBuffer)` -> "need at least 168 bytes, got 0".
`ArrayBuffer` instead of `Uint8Array` is the likely one in plain JS.
Fix: one `asBytes(x)` helper (accept `Uint8Array`, wrap `ArrayBuffer`, else `TypeError`) for `fromBytes` and `addAttachment`. Strings: optional.
Impact: only wrong-type input. Test: the calls above.

## BIND-13 Python `write_columns` refuses strided arrays
**Severity low · effort S · reproduced** · `src/python.rs` `write_columns` (`contiguous`)

`a[::2]`, `a[::-1]` or the columns of a 2-D array -> `MdfException: Array not contiguous: …`. Misaligned arrays are already copied a few lines above
(`!array.is_aligned()`); the documented rule is only the dtype. A big-endian `>f8` array is told it "must be … float64".
Fix: also copy when `!array.is_c_contiguous()`. Impact: failing calls work; no API change. Test: `arr2d[:, 1]`, `a[::-1]`.

## BIND-14 Packaging and typing details
**Severity low · effort S · reproduced**
- `dist-web/types.d.ts:110` keeps `import("./range-source")` without `.js`: `scripts/fix-web-esm.mjs` rewrites only `from "…"`. With `moduleResolution` node16/nodenext
  and `skipLibCheck: false`, `tsc` fails with TS2835. Fix: use a normal `import type` in `js/src/types.ts`, or extend the regex.
- `mf4_rs` stubs type `Signal.values`, `Signal.timestamps`, `values()` and `conversion()` as `Any`, so mypy checks nothing on them
  (`numpy.typing.NDArray` / `dict[str, Any] | None` would). `stubtest` otherwise finds only three trivia (`__all__`, positional-only `key`).
- `"U" in mdf` and `for x in mdf` in Python raise `MdfException: channel key must be …`, because Python falls back to `mdf[0]`. A `TypeError` for a wrong key *type* is
  the convention; note that changing it would break `except MdfException` callers.
- Python text with a lone surrogate (`"a\ud800b"`) is stored as three U+FFFD without an error (`s.to_string()`); JS stores one. `s.to_str()?` would raise instead.

## BIND-15 Small duplication in `wasm.rs`
**Severity low · effort S · read**
`conversion_step` and `read_window_step` build the `{done, needed, …}` object by hand although `gap_step` exists; `IndexBuilder::step` repeats the body of
`build_index_step`, which the TS wrapper no longer calls (kept as a "compatibility shim" in the internal module). Share one function; keep the export.
Absolute-time conversion exists twice with different handling of non-finite times: `PySignal::to_series` falls back to raw seconds, `toAbsoluteNs` writes `0n`.
No other lookup, window or decoding logic was found in the bindings. Impact: none.

---
## Checked and fine
- **Integers above 2^53:** TS `read` returns exact `bigint`; Python `read`/`values` and TS `values` give rounded `float64`, as documented. 2^64-1 round-trips on writing in Python.
- **Mdf vs MdfIndex:** same values and errors for all probed windows and groups in both languages (negative, fractional, NaN, past the end, start > end, both kinds, 0 records).
- **Argument errors:** Python raises `OverflowError`/`TypeError`/`ValueError` for wrong types, never a panic (except BIND-5). `group` accepts numpy ints and refuses bools.
- **Writer:** second `finalize` and use after it give clear errors; a dropped writer leaves a readable file without the open block's records; `None`/`null` refused and the writer stays usable.
- **Memory:** 30 cycles of open/read/index with errors in Python end below the starting RSS; 11 open/values/dispose cycles in wasm stay flat.
- **Threads:** 8 threads reading one `Mdf` work. `set_source` during a read in another thread raises `RuntimeError: Already borrowed` (safe).
- **Exports:** ESM named imports and `require("mf4-rs")` work from the packed tarball, `mf4-rs/web` imports in Node; all needed files are packed. Types compile in node16, nodenext and bundler modes with `skipLibCheck`.
  `require("mf4-rs/web")` and `mf4-rs/package.json` are not exported (ESM-only by design).
- **Default arguments:** the bindings' defaults match the core's; TS build tuning options are listed extras.
- `ChannelNotFoundError` maps correctly in both languages, also with a group position, and `instanceof` works.
- **Stubs are fresh:** `cargo run --features stubs --bin stub_gen` in the copy gives files identical to the committed ones.
