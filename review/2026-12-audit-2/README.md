# Second code audit, December 2026

126 findings from 14 reviews of v6.0.0, what was done about each, and what is left for the maintainer to decide.

- **Audited:** v6.0.0, commit `43ebfe7`, on 2026-12-24. Line numbers in the notes refer to that commit.
- **How:** one reviewer per question, each working from the code and from scratch copies: duplication, bindings, writer, conversions, robustness, documentation and CI, agreement between readers, whole workflows, API, resource use, portability, remote reading, unannounced changes since v5.2, random writer sessions, and test gaps found by mutation.
- **Evidence:** the full text of every finding, with reproduction and what was checked and found fine, is in [`notes/`](notes). Paths there that start with `$S` point to a scratch folder that was not kept.

## Outcome

| | Findings |
|---|---|
| Fixed, or the behaviour documented | 106 |
| Fixed in part | 5 |
| Open: a decision for the maintainer, or not worth the risk now | 14 |
| Rejected by the maintainer | 1 |

The most serious ones were silent: records lost when a file was finalized with a group still open, records at the edge of a UTC cut dropped in Python, 16-bit floats read as `NaN`, and files that made the TypeScript reader hang.

### Did anything else change?

The same program ([`compare.rs`](compare.rs)) was built against `43ebfe7` and against the fixed code, and asked both for metadata, whole, raw and windowed reads through `Mdf` and `MdfIndex`, conversions, time ranges, byte ranges, cut, merge and column conversion, and for the same reads of each output. The input was 2,113 different files that the reviews had made, most of them small and many damaged. Of 602,014 answers, 598,438 were equal. The rest comes from 20 files, and each is an intended fix:

| Files | Difference | Finding |
|---|---|---|
| 6 | Only byte positions in a tool's output, because more metadata is copied | PAR-2, FLOW-5 |
| 3 | 16-bit floats have values instead of `NaN` | WRI-6 |
| 3 | A damaged compressed block is an error in `Mdf` too, instead of fewer records | ROB-8 |
| 3 | Cut and merge refuse a channel whose conversion is damaged, instead of writing raw values | DUP2-1, REGR-2 |
| 2 | Interpolation is exact at the table's own points | CONV-3 |
| 2 | Cutting with `NaN` bounds is refused, instead of writing an empty file | FLOW-6 |
| 1 | A chain of conversions that the readers accept can be converted | DUP2-3 |

Not covered by this comparison: the writer, HTTP and the TypeScript package. Those rest on the test suites. Neither Windows nor macOS was run.

### Tests

All suites pass on the final code: 475 Rust tests, 89 TypeScript tests, the 10 Python test files (with asammdf 8.8.35), the three contract tests, and clippy for `http`, `pyo3` and wasm.

Where practical, a fix came with a test that was run against the old code and failed there. Known exceptions: the new TypeScript tests and the test for WRI-9 were not run against the old code (the reviewers had reproduced those faults), and changes marked *read* in the notes had no failure to reproduce. The release workflow's two scripts were run in throw-away repositories; the workflow itself has not run.

## Decisions for the maintainer

**Decided and done on 2026-12-25:**

- FLOW-1: a merge has one start time, the earlier one, and all times count from it.
- FLOW-2: a merge joins only groups with the same name.
- CONV-1b: a value that cannot be converted is an error; reading it raw still works. This holds for unknown formulas and conversion types, missing coefficients and broken references. Cut, merge and column conversion refuse the last ones, as the copy would otherwise give a value.
- API-1: a unit stored only in the conversion is used.
- REGR-1: no warning about files written by v5.2.

These change results on purpose. Three new reviewers checked them and the whole branch, and what they found was fixed. The comparison above was then repeated: 26 files differ, the 20 in the table and six whose channels now show the unit of their conversion. (It merges each file with itself, so it says nothing about shifted times. Those rest on `tests/merge_times.rs`, a comparison with asammdf, and about 24,000 random merges by a reviewer.)

Left as it is: a time channel's conversion may state a physical range, which a merge does not widen by the shift.

**Still open.** Each of these would change what users see, so nothing was done beyond documenting it where that helps.

| ID | Question | Recommendation |
|---|---|---|
| DUP2-2 | `MdfIndex` refuses a string channel whose list declares wrong offsets, `Mdf` reads it, perhaps wrongly. Refuse in both? | Yes, it is the only known disagreement between the readers |
| FLOW-4 | A recording that was never finalized looks finished and shows only its first 4 MB. Mark it `UnFinMF ` until `finalize`? | Yes, but such files could then no longer be read in part |
| REM-3, FLOW-8 | A replaced file of the same size is read with the old index. Compare the `ETag` or the start time? | Compare the `ETag` over HTTP, where it costs nothing |
| BIND-9 | An empty text channel comes back as `float64` in Python | Change it in the next major release |
| BIND-5 | Using a Python `MdfWriter` from another thread panics | Documented. A fix needs a redesign or `unsafe` |
| ROB-4 | Text values repeated by a small file can fill the memory | Needs a limit, and a value for it |
| FLOW-3 | `to_series` treats an angle or distance axis as time | Needs the axis type in `Signal` and in the index format |
| CONV-2 | CANopen dates and complex numbers read as nothing | Documented. Decoding them is a feature |
| PAR-4 | A maximum-length channel gives its whole field, not only the valid part | Cut and merge now keep the link; cutting the values short would change results |
| RES-7 | Saved indexes are pretty-printed; compact ones would be about half the size | Change it |
| REGR-5, DUP2-11 | Merge refuses empty unsorted groups; three hidden functions are unused | Leave until the next major release |
| DOC-7, DOC-8 | No Intel Mac wheels; Windows, macOS and old Pythons are never tested | Add test jobs for Windows and macOS first |
| DOC-10, DOC-11 | Actions are not pinned to commits; one registry can publish while another fails | Pin those in the release workflow |
| DOC-14 | PyPI shows the author as `David <david@example.com>` | Correct it |

## All findings

Severity as the reviewer gave it. *done* means fixed; *documented* means the behaviour stays and is now described.

### Wrong or lost data

| ID | Severity | Finding | Status |
|---|---|---|---|
| WRI-1, BIND-2 | high | `finalize()` with an open data block loses its records | done |
| WRI-2 | high | A second `start_data_block` discards the first records | done, refused |
| WRI-6 | high | 16-bit floats read as `NaN` | done |
| BIND-1 | high | `cut_mdf_by_utc` drops records at the bounds given as `datetime` or text | done |
| PAR-1 | high | One `NaN` time makes a time window drop records | done, refused |
| CONV-1 | high | An unknown formula gives raw values | done: more functions; others are an error |
| DUP2-1, REGR-2 | high | Cut and merge turn an unreadable conversion into raw values | done, refused |
| DUP2-2 | high | `Mdf` reads wrong strings where `MdfIndex` refuses | open, decision |
| FLOW-1 | high | Merge ignores different start times | done: one start time, times shifted |
| FLOW-2 | high | Merge joins groups with different names | done: only equal names are joined |
| REGR-1 | high | v5.2 wrote damaged files, not announced | rejected by the maintainer: earlier files need no notice |
| WRI-3 | medium | Channels added after `start_data_block` read as invented values | done, refused |
| WRI-4 | medium | More than 65,534 labels wrap | done, refused |
| WRI-7 | medium | `add_channel_group_with(Some(..))` returns another group's data | done |
| WFZ-1 | medium | A failed write counts records that are not in the file | done |
| BIND-6 | medium | TypeScript `attachmentData` with a bad index returns another attachment | done |
| PAR-2 | medium | Cut and merge drop file and group comments | done |
| PAR-3 | medium | Column conversion loses a time channel's name | done |
| PAR-4 | medium | Maximum-length channels ignore their size channel | part, decision |
| CONV-2 | medium | CANopen and complex values read as nothing | documented |
| FLOW-3 | medium | An angle, distance or index axis is treated as time | part: UTC cut done, `to_series` open |
| FLOW-4 | medium | An unfinished recording looks finished | open, decision |
| API-1 | medium | A unit kept in the conversion is lost | done |
| API-3 | medium | A second `set_time_channel` has no effect | done |
| WRI-5 | low | Label keys beyond 2^53 are rounded | done |
| WRI-8, API-7 | low | Writer calls in the wrong order give broken files or unclear errors | done |
| WRI-9 | low | An I/O error inflates the record count | done |
| WRI-10 | low | A value too long for its channel is cut off | done, refused |
| WRI-11 | low | Text ends at a NUL | documented |
| WRI-12 | low | Local start times are taken as UTC | documented |
| WFZ-2 | low | Ids of the wrong kind patch the wrong block | done |
| CONV-3, CONV-4 | low | Interpolation and linear rational conversions are inexact at the edges | done |
| PAR-5 | low | Members of structure channels are left out | documented |
| FLOW-5 | low | Cut and merge drop the start angle and distance | done |
| FLOW-6 | low | `NaN` cut bounds write an empty file | done |
| FLOW-7 | low | A third merge keeps virtual channels apart | documented |
| REGR-5 | low | Merge refuses a data group with several empty channel groups | open, decision |
| FLOW-8, REM-3 | low | A replaced file of the same size is not noticed | documented, decision |
| BIND-10, BIND-11 | low | Too large a `bigint` becomes `Infinity` or wraps | done |
| BIND-9 | low | Empty text results change type in Python | open, decision |

### Crashes, hangs and hostile input

| ID | Severity | Finding | Status |
|---|---|---|---|
| REM-1 | high | TypeScript hangs on a cut-off file | done |
| BIND-5 | medium | A writer used from another thread panics | documented, decision |
| ROB-1 | medium | A redirect without a host panics | done |
| ROB-2, ROB-3 | medium | Shared or overlapping blocks make outputs of any size | done |
| ROB-4 | medium | Decoded text can fill the memory | open, decision |
| ROB-5 | medium | A forged index aborts the process | done |
| ROB-6, ROB-7 | low | Limits trust a server's size; an overflow skips one | done |
| ROB-8 | low | `Mdf` drops a damaged compressed block without a word | done |
| ROB-9, ROB-10 | low | Output files were readable by others while written; a failed `save` destroyed the old index | done |
| ROB-11 | low | Work per record grew with the conversion's size | done for formulas and labels, not for range tables |
| ROB-12, REM-9 | low | Short answers of a source fail or loop | done |
| REGR-3 | low | One damaged conversion failed the whole `file_layout` | done |
| PORT-1 | low | A record over 4 GiB panics the writer | done, refused |

### Remote reading and bindings

| ID | Severity | Finding | Status |
|---|---|---|---|
| REM-2 | medium | A server without ranges: the index builds, reads fail | documented, and the message says what works |
| REM-4 | medium | TypeScript downloads such a file once per request | done |
| REM-5 | low | Error messages hold signed URLs | done |
| REM-6, REM-7, REM-8 | low | Useless retries; a file source that stays broken | done |
| REM-10 | low | Time windows of a cut-off file fail | documented |
| BIND-3 | medium | A second `dispose()` throws | done |
| BIND-4 | medium | Long Python calls hold the GIL | done, except `from_bytes` |
| BIND-7, BIND-8 | medium | A failed `init()` cannot be retried; files held twice in wasm | done |
| BIND-12, BIND-13 | low | Unchecked JS arguments; strided arrays refused | done |
| BIND-14 | low | Packaging and typing details | part |
| API-2 | medium | Errors do not name the file | done; `read_many` does not name the channel |
| API-4, API-5 | low | The documented error kinds were incomplete | documented |
| API-6 | low | Parts of the contract were never compared | done for options and column types |
| REGR-4 | low | Large groups of virtual channels are refused when read as a whole | documented |

### Efficiency and duplication

| ID | Severity | Finding | Status |
|---|---|---|---|
| RES-1 | medium | Each channel of a group fetched the group again | done for `MdfIndex` |
| RES-2 | medium | The last chunk was downloaded for every read | done |
| RES-3 | medium | A time window fetched a compressed block per probe | done. In the new test: 106 fetches of 13 blocks before, at most two per block now |
| RES-4 | low | Inflating a block took 3.3 times its size | done |
| RES-5 | low | Cut and merge hold a string channel's output twice | open |
| RES-6 | low | `from_bytes` held the file twice | done |
| RES-7 | low | Pretty-printed index | open, decision |
| RES-8 | low | `conversion()` downloaded 1 MiB for one block | done |
| DUP2-3, DUP2-4 | medium, low | The converter was stricter about conversion chains than the readers | done |
| DUP2-5, BIND-15, DUP2-6, DUP2-8, DUP2-10 | low | Repeated code and wrong comments | done |
| DUP2-7 | low | Channel kinds are spelled out in many places | open |
| DUP2-9 | low | Small repeats | part: the lookups and the conversion copy |
| DUP2-11 | low | Unused hidden functions | open, decision |

### Documentation, releases and tests

| ID | Severity | Finding | Status |
|---|---|---|---|
| DOC-1 | medium | `pip install` left out `numpy` | done |
| DOC-2 | medium | A failure after the tag blocked the release | done: atomic push, GitHub Release on its own, README corrected |
| DOC-3 | medium | A footer in the PR body turned the API check off without a major release | done: only `!` in the title counts |
| DOC-4, DOC-5 | medium, low | Prose could publish a major version; the changelog missed footers | done |
| DOC-6 | medium | OpenSSL was compiled where it is not used | done |
| DOC-7 | medium | Intel Mac wheels promised, not built | text corrected |
| DOC-8 | medium | Windows, macOS and old Pythons untested | open, decision |
| DOC-9 | low | The oldest supported Rust was not checked | done, 1.88 builds |
| DOC-10 | medium | Release jobs had too many rights | part: rights reduced, actions not pinned |
| DOC-11 | low | Registries publish independently | open, decision |
| DOC-12, DOC-13 | low | Wrong or stale statements | done |
| DOC-14 | low | Package metadata | open, decision |
| PORT-2 | low | Wrong sizes in one message for files over 4 GiB on 32-bit | open, text only |
| PORT-3 | low | Windows does not replace a mapped file | documented |
| TEST-1 to TEST-9 | medium to low | Faults no test would notice | done |
| TEST-10, TEST-11, TEST-13 | low | Fuzz crate never built; time limits; weak assertions | done |
| TEST-12 | low | Fixed file names in the temporary folder | open |

## Found fine

- `Mdf` and `MdfIndex` gave the same answers for 3,500 random files.
- 8,094 random writer sessions read back exactly.
- Files over 4 GiB read correctly in wasm.
- Where v6 and v5.2 differ on the 463 undamaged files of the test suite, v6 is right.
