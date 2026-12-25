# API CONTRACT AND ERRORS (API), commit 43ebfe7

Scripts: `work/api/p1.py` to `p8.py`, `p5.cjs` (run with `work/bind/venv/bin/python`, and `node p5.cjs ../bind/repo/js/dist/src/index.js`).

## API-1: a unit stored only on the conversion is reported as "no unit"
**Severity medium, effort S/M, reproduced** (asammdf 8 as reference). Where: `src/api/channel.rs:94` `unit()`, `src/parsing/reader_walk.rs:254` (index build). `cc_md_unit` is parsed (`src/blocks/conversion/base.rs:32,116`) and copied, but no reader uses it.
- Problem: a `##CC` has its own unit link, `cc_md_unit`. The MDF specification makes it the unit of the converted value when the channel defines none (rule quoted from memory; the text was not at hand). `Signal.unit` and `ChannelInfo.unit` ("Physical unit, if any") come only from `cn_md_unit`, so the unit is silently lost.
- Reproduction (`p3.py`, `p7.py`): asammdf file with `cn_md_unit` NIL and `cc_md_unit` = "km/h":
```
asammdf select().unit 'km/h'   get_channel_unit() 'km/h'   get(raw=True).unit 'km/h'   (get() itself returns '')
Mdf      read().unit None   channel().unit None
MdfIndex read().unit None   channel().unit None
```
- Fix: use `cn_md_unit`, and `cc_md_unit` only when that link is NIL, in one core helper used by both readers. Where both exist the channel's unit must keep winning (asammdf prefers the conversion's; the specification prefers the channel's). `from_url` defers conversions, so the index build must fetch the `##CC` link section and the text for channels without a unit, or resolve the unit with the conversion on first read; the first keeps `Mdf` and `MdfIndex` metadata identical at the cost of some extra metadata requests.
- Impact: `None` becomes a unit for such files; nothing else changes. No signature change; add the precedence to docs/API.md. Saved indexes need rebuilding.
- Test: unit on CN only, CC only, both, neither; `Mdf`, `MdfIndex` from file, range reader and JSON.

## API-2: errors do not say which file, URL or channel failed
**Severity medium, effort M, reproduced** (`p1.py`, `p3.py`, `p4.py`).
| Call | Message |
|---|---|
| `merge_files(out, a, missing)`, either input, or a missing output folder | `I/O error: No such file or directory (os error 2)`, the same for all three |
| `Mdf`/`MdfIndex`/`FileLayout.from_file`, `cut`, `to_column_oriented`, `MdfWriter`, `load`, `save` with a bad path | same text |
| `merge_files` with one non-MDF input | `Invalid file identifier: Expected "MDF     ", found hello wo`, not which input |
| `Mdf.from_url`, `MdfIndex.from_url`, `read` on a URL that gives 404 | `HTTP request failed with status 404`, no URL (a refused connection does name it) |
| `read_many([...])` with one damaged `##CC` | `Invalid block identifier: Expected "##CC", got "##XX"`, no channel, no address |
| truncated or empty file | `Buffer too small at src/blocks/common.rs:311: need at least 488 bytes, got 300`: a line of the library's source, not a position in the file |
- `set_source` already does it right: `cannot open source 'missing.mf4': No such file…`. Python's `MdfException` carries only the text, so the text is all a user gets. TypeScript names the path (Node's own error).
- Where: `src/parsing/mdf_file.rs:62`, `src/mapping.rs:74,84`, `src/io/mod.rs:88,143`, `src/writer/mdf_writer/io.rs:221`, `src/index/persist.rs`, `src/output_file.rs`; `src/error.rs` `http_status`; `src/merge.rs`.
- Fix: one helper that wraps an `io::Error` with the path and keeps its `kind()`, used at each open/create/save; the URL (without its query, which may hold a presigned signature) in `http_status`; in `read_many`, `cut`, `merge` add the channel / input through text that keeps the variant (`MdfError::within` turns other variants into `InvalidFile`, so it is not usable as is for this).
- Impact: message text only; variants, `ErrorKind` and HTTP status stay. `raw_os_error()` of a wrapped error becomes `None`: check callers.
- Test: message contains the path for each entry point; for merge, the right input; `kind() == NotFound`.

## API-3: `set_time_channel` on a second channel succeeds but does not change the time axis
**Severity medium, effort S, reproduced** (`p2.py`, `p6.py`). Where: `src/writer/mdf_writer/init.rs:466`.
- Problem: docs/API.md: "Mark an existing channel as the master". The old master is not unmarked, so the group has two. The readers here take the first, asammdf the last: the same file has two different time axes, with no error.
- Reproduction: `add_time_channel(g,"T1")`, `v = add_float_channel(g,"V")`, `set_time_channel(v)`, record `[1.0, 2.0]`:
```
mf4-rs   master_channel 'T1', channels T1 and V both is_master=True, read("V").timestamps [1.]
asammdf  masters_db {0: 1}, get("V").timestamps [2.]
```
- Same function, text channel: `set_time_channel(string_channel)` returns without an error; the mistake shows only at `start_data_block`, as `Not supported: channel 'Label' has data type StringUtf8 which the record encoder cannot write (…); use a VLSD channel for strings`, which misleads, and the group can no longer be written (`p8.py`).
- Fix: when another channel of the group is the time master, set it back to a plain channel (type 0, sync 0); refuse a variable-length channel with `InvalidArgument`. Leave `add_channel_with` (which can build other masters, such as angle) alone.
- Impact: only files with two time masters change; a text channel is refused earlier. No signature change.
- Test: both cases, in `scenario.json` or a writer test.

## API-4: docs/API.md lists 7 error kinds; damaged files give others
**Severity low, effort S, reproduced / read.** Rule 5: "In Rust the other failures have kinds too: `InvalidFile`, `InvalidIndex`, `Unsupported`, `InvalidArgument`, `Http`, `Json` and `IOError`". The commonest bad-file cases give none of these: not an MDF file → `FileIdentifierError`; cut-off file → `TooShortBuffer`; wrong block → `BlockIDError`; cyclic chain → `BlockLinkError`; conversions → `ConversionChainTooDeep` / `ConversionChainCycle`. A caller that matches `InvalidFile` for "the file is damaged" misses them. For the same damaged data block, `BlockIDError` texts also differ by path (`"##DT / ##DV / ##DZ / …"` in another order for the index; the converter puts the address in the `actual` field: `got "##XX at 0x510"`).
- Fix: complete the list in the document (no code change). Merging the variants would be a breaking change and is not proposed.

## API-5: "one error with the same text" does not hold in TypeScript, and the contract tests cannot see it
**Severity low, effort S, reproduced.** Rule 5 promises the same text in Python and TypeScript. Observed:
| Failure | Python | TypeScript |
|---|---|---|
| both windows | `Invalid argument: select either a time window …, not both` | `Pass either startTime/endTime or startRecord/recordCount, not both.` |
| no source | `Invalid argument: no data source attached to index; …` | `MdfIndex has no source to read from: …` |
| NaN bound | `MdfException` `Invalid argument: start_time must not be NaN` | `RangeError` `startTime must be a number, got NaN` |
| negative record | `OverflowError: can't convert negative int to unsigned`, names no argument, not an `MdfException` | `RangeError: startRecord must be a non-negative integer, got -1` |
- The golden test reduces every failure to `"error"` or `"error: channel not found"`, so neither the kind nor the text is compared.
- Fix: weaken the sentence ("the same information; argument names follow the language") and state that bad argument types and ranges raise the language's own error. In Python name the argument for negative / too large records (as `group` does already). Optionally put the Rust kind in the golden file.
- Impact: documentation, and one Python message.

## API-6: some contract entries are never compared
**Severity low, effort S, reproduced for Python, read for the others.**
- In a copy of the contract I added a `bogus` field to `ReadOptions`, `TimeRange` and `ConversionInfo`, emptied Rust's `GroupInfo.methods` and set the TypeScript base error to `Bogus`; `tests/test_api_contract.py` still passed 11/11. The Rust test does compare fields and methods, so the first four fail there; `errors` is compared only by Python and only for Python.
- TypeScript: `ReadOptions` fields are never compared with the contract; `ConversionInfo` and `AttachmentInfo` only as a subset, so a field missing from the binding passes. Python: `ReadOptions` keyword names of `read` / `values` / `read_many` never compared; `ConversionInfo` only as a subset.
- `ColumnOptions` / `ColumnReport` fields are described in docs/API.md as common to all languages but are not in the JSON, so no test guards them. Defaults, types and nullability are not in the JSON either; only the golden data covers them, partly.
- `canonical()` drops null-valued object fields before comparing, so a field that is missing in one language and `null` in another passes.
- Fix: check Python's `inspect.signature` keywords (minus `name` / `names`) and a TypeScript `Record<keyof ReadOptions, true>` literal against `ReadOptions.fields`; assert the union of `ConversionInfo` keys over a few conversions equals the contract; add the two column types to the JSON.
- Impact: tests and JSON only.

## API-7: writer calls in the wrong order or with an unknown id report internal names
**Severity low, effort S, reproduced** (`p2.py`, `p3.py`).
```
add_channel_group before init_mdf_file     Source block 'hd_block' not found
set_start_time before init_mdf_file        Block 'hd_block' not found
add_linear_conversion("nope", …)           Source block 'nope' not found
set_channel_group_comment("nope", …)       Source block 'nope' not found
start_data_block("nope")                   unknown channel group            (id not named)
write_columns with too few columns         column count does not match encoder count
finish_data_block twice                    no open DT block for this channel group
```
`write_record`, `add_float_channel` and `add_attachment` give good messages for the same mistakes ("unknown channel group 'nope'", "expected 7 values for this group, got 1").
- Fix: check "initialised" and the id at the top of these methods with the wording that already exists in `simple.rs:281,300`. All stay `InvalidArgument`. Do together with WRI-8. Message text only.

## Checked and fine
Run in Python on `Mdf` and `MdfIndex` (identical answers and errors), and most of it in TypeScript on both classes:
- Windows: inclusive time bounds; reversed time window is empty; ±infinity; NaN refused; `start_record` = record count gives nothing, one more is an error; `record_count` alone starts at 0; both kinds of window refused, also for an unknown name and an empty `read_many`; time window on the master itself, on a group without a master (error) and on an empty one (empty).
- Groups: repeated name takes the first, position reaches the second; unnamed group by position only (`""` finds nothing); position past the end → *channel not found*, `#99`; `True`, `1.0`, `1.5`, `NaN`, negative and too large positions refused with the documented types; numpy integers accepted; `null` / `None` / `undefined` mean no group.
- `time_range`: error without a master, nothing for an empty group. `conversion`: `None` / `null`. `group` / `channel`: nothing for unknown names. The five data operations: *channel not found*, also on an index without a source.
- `raw` leaves timestamps physical; text channels give `NaN` from `values`; `read_many` keeps order and duplicates, fails first on an unknown name, returns an empty list for no names.
- Index: `save` / `load` / `from_json` keep answers; source not serialised; wrong-size source refused with both sizes; bad JSON gives a JSON error. Indexes carry no format version; only additive changes with defaults were seen in the fields read, so no finding.
- `byte_ranges`: refused for variable-length channels (`Unsupported`), out-of-range window `InvalidArgument`.
- `write_record`: 7 channel kinds × 25 Python and 5 × 17 TypeScript values follow the documented rules; the two languages agree on the shared kinds of value. Refused record leaves the writer usable. (Python also takes `Decimal`, `Fraction` and 0-d arrays as numbers.)
- `write_columns`: wrong dtype, unequal lengths and wrong count refused. `add_channel` refuses every type the document says it refuses.
- `attachment_data` out of range: `InvalidArgument`. `add_attachment` during an open block refused.
- `cut_mdf_by_utc` without a start time: clear error. Reversed cut bounds: empty groups, as a reversed read window.
- Rust contract test: no `pub const/async/unsafe fn` exists that its text parser would miss.

Not checked: column options in TypeScript, `FetchRangeSource` options and timeouts, custom `RangeSource` errors, browser entry point.
