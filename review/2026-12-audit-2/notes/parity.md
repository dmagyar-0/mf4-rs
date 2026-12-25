# PARITY: do all paths over the same file agree?

Crate: `$S/work/parity` (`src/build.rs` raw-byte MDF generator, `src/main.rs` differential run, `src/bin/hand.rs` the reproductions below:
`CARGO_TARGET_DIR=$S/work/parity/target cargo run --release --bin hand`). `parity_repro.rs` next to this file is a copy of `hand.rs`.

**Summary:** `Mdf` and `MdfIndex` never disagreed. The findings are places where a read by time disagrees with the data (PAR-1)
and where cut, merge or column conversion loses something (PAR-2 to PAR-5).

## PAR-1: one NaN or invalidated time stamp makes a time window silently drop records
- Severity: high (wrong data without an error) · Effort: S/M · Evidence: reproduced
- Where: `src/types.rs` `search_time_window` / `check_non_decreasing` (skips NaN), `src/api/mdf.rs:433-440` (`value_at` honours the master's invalidation bit), `src/index/decode.rs:151` `time_of` (same).
- Problem: the search tests `v < start` and `v <= end`. Both are false for NaN, so a probed NaN counts as "after the window" and everything behind it is discarded. NaN arises from a NaN float **or from a valid number whose invalidation bit is set**. `check_non_decreasing` skips NaN, so there is no error. Whether it goes wrong depends on whether the search happens to probe that record.
  docs/API.md promises an invalid-argument error "rather than returning an arbitrary part of the data" for an unusable axis. `cut_mdf_by_time` ignores the bit on purpose ("a record must not be lost for it") and so returns other records than `read` for the same bounds.
- Reproduction (master f64 0..9, u8 value = record number, 10 records):

  | File | Window | `Mdf` = `MdfIndex` | cut |
  |---|---|---|---|
  | record 4's time is NaN | 2..8 | values 2, 3 | 2, 3, 5, 6, 7, 8 |
  | record 4's time is NaN | 6..8 | **empty, `Ok`** | 6, 7, 8 |
  | record 4 has the master's invalidation bit | 6..8 | **empty, `Ok`** | 6, 7, 8 |
  | records 0 and 9 have the bit | 2..8 | **empty, `Ok`** | 2 to 8 |
  | master has `cn_flags` bit 0 (all invalid) | 2..8 | **empty, `Ok`** | 2 to 8 |

- Fix: (a) probe with validity ignored, as cut does: `prepare_times()` in `Mdf::record_window`, `ignoring_validity()` in `MdfIndex::time_of`. This solves every invalidation-bit case. (`time_of` may also serve `time_range`; keep that one's result as it is.)
  (b) for a probed value that really is NaN, return the existing "time axis is not usable, select a record window" `InvalidArgument`. A probe-independent alternative is to use the next non-NaN time after it as its value, which keeps the predicate monotonic but costs reads over a URL.
- Impact: windows that returned too few records return the right ones (a) or an error (b). Timestamps in the result stay NaN for flagged records. No API change. The TypeScript path uses the same search.
- Test: the table above, for `Mdf`, a local, a range-built and a JSON index.

## PAR-2: cut and merge drop the file comment and the data group comments
- Severity: medium (metadata loss, no error) · Effort: S · Evidence: reproduced
- Where: `src/cut.rs` `cut_to_file`, `src/merge.rs` `merge_to_file` (only `copy_start_time` is taken from `##HD`), `src/copy.rs` `copy_group` (no `dg_md_comment`). `src/column.rs` `build_layout` copies both.
- Problem: `hd_md_comment` holds author, project, subject and measurement description. Cut, merge and column conversion treat the same input differently.
- Reproduction (file with an `##MD` header comment and a `##TX` data group comment; link values in the output):
  ```
  source  HD comment 1336  DG comments [1400]
  cut     HD comment 0     DG comments [0]
  merge   HD comment 0     DG comments [0]
  column  HD comment 168   DG comments [752, 752, 752]
  ```
- Fix: clone `hd_md_comment` (merge: the first file's, like its start time and history) and each data group's comment with `clone_block_to_writer`, and patch the links.
- Impact: outputs gain the blocks; samples and API unchanged. `Mdf` has no accessor for these texts, so only `FileLayout` and other tools see it.
- Test: input with both comments; follow the links in the cut, merged and converted output.

## PAR-3: column conversion loses a time channel whose name differs from the one it is shared with
- Severity: medium · Effort: S · Evidence: reproduced
- Where: `src/column.rs` `prescan`, `Key` (line 1492): compares records, type, layout, flags, conversion address and unit, but not the channel's name (nor comment or source).
- Problem: with the default `share_identical_time`, a group whose time stamps equal an earlier group's uses that group's channel, also when its own has another name. The channel disappears and `skipped_channels` stays empty. docs/API.md documents only that the *group* name is shared, "but its time channel is found under each".
- Reproduction: group A = `time_a`, `v`; group B = `time_b`, `w`; same time stamps.
  ```
  skipped []  shared 1
  source names ["time_a", "v", "time_b", "w"], values("time_b") has 10 values
  column names ["time_a", "v", "w"], values("time_b") and values("time_b", group "B"): ChannelNotFound
  ```
- Fix: add the master's name text to `Key` (consider comment and source too).
- Impact: such files get one more time group. Files whose masters have equal names are unchanged. No API change.
- Test: the example above; plus equal names still give `shared_time_groups == 1`.

## PAR-4: maximum-length channels (`cn_type` 5) ignore their size channel, and every conversion drops the link
- Severity: medium · Effort: M (reading), S (keeping the link) · Evidence: reproduced (behaviour); the meaning of `cn_data` for type 5 is from the specification as I know it, so check the text before changing the reader
- Where: `src/parsing/decoder.rs` `decode_value_internal` (type 5 is read as fixed length), `src/copy.rs` `copy_channel_links` (`data: 0`), `src/column.rs` (writes the column as type 0).
- Problem: `cn_data` of such a channel refers to the channel with the number of valid bytes per record. `Mdf` and `MdfIndex` both return the whole field, including the unused bytes. Cut and merge keep type 5 with a NIL link, so the length cannot be recovered from the output by any reader. Column conversion turns the channel into an ordinary one without saying so. The limitation is not in the docs.
- Reproduction (4-byte field, sizes 0, 1, 3): read gives `[9,9,9,9]`, `[7,9,9,9]`, `[1,2,3,9]` instead of `[]`, `[7]`, `[1,2,3]`. CN `(type, cn_data)`: source `(5, 512)`, cut `(5, 0)`, merge `(5, 0)`, column `(0, 0)`.
- Fix: smallest step: when the link points at a channel of the same group, patch it to that channel's copy in cut / merge, list the channel in `skipped_channels` (or document it) for columns, and document that reads return the maximum length. Full step: truncate in the shared `RecordDecoder` (the index then needs the size channel's position, a serde-defaulted field).
- Impact: smallest step: output links only. Full step: values of these channels change.
- Test: the example above through read, cut, merge and column conversion.

## PAR-5: members of structure channels are dropped without a word by `Mdf`, `MdfIndex`, cut and merge
- Severity: low · Effort: S (document / report), M (support) · Evidence: reproduced
- Where: `src/parsing/mdf_file.rs`, `src/parsing/reader_walk.rs` (only `##CA` compositions are followed), `src/copy.rs` (`component_addr: 0`).
- Problem: a `##CN` whose composition is a list of `##CN` shows only as its parent. Column conversion says so in `skipped_channels`; the others do not, and docs/API.md mentions only unsupported array kinds. Cut removes the member channels for other readers as well, although the parent's bytes are kept.
- Reproduction: `t`, `struct` with composition member `member`: names `["t", "struct"]` in both readers; `##CN` blocks 3 in the source, 2 after the cut; column: `skipped ["G/struct: structure (##CN composition) channels are not supported"]`.
- Fix: document it in docs/API.md and docs/asammdf-comparison.md; later, list the members as channels in both walks (offsets are relative to the record).
- Impact: documentation only, or new channels in `channel_names`.
- Test: assert the documented behaviour.

## Checked and fine
Random differential run (hand-built bytes, not the crate's writer). After removing cases that are documented behaviour or were errors of the harness, **no mismatch** in:

| Build | Files | Reads compared | Cuts / merges / conversions |
|---|---|---|---|
| Unmodified v6.0.0, release with debug assertions and overflow checks | 3,500 | about 590,000 | 2,800 / 2,400 / 3,500 |
| Copy with thresholds shrunk (threads from 50 samples, 100-byte coalesced reads, 3-record cut batches, 50-byte `##LD` joins, 300-byte `##DT`, 512-byte inflate cache and read-ahead, 32-byte conversion chunks), so that every fast path and boundary runs | 350 | 55,000 | 270 / 220 / 350 |
| The same copy, index built and read over HTTP from a local server (64, 300 or 5,000-byte chunks) | 70 | 12,000 | - |

- File contents: integers of 1 to 64 bits at any bit offset, LE and BE; f32 / f64 (LE, BE, bit offset, 16-bit); NaN, ±0, infinity, subnormal; Latin-1 / UTF-8 / UTF-16 LE and BE (also invalid UTF-8); byte arrays, MIME, CANopen, complex; VLSD with shared, reused and 32-bit offsets and streams shared by two channels; `##CA` 1-D / 2-D, column-major, gaps, per-element invalidation bits; virtual master and data channels; masters f64 LE/BE, scaled integer, 24-bit BE, not first in the group, with repeated times; per-record and all-invalid flags; all conversion types, nested, NIL references, defaults, broken formula.
- Storage: single `##DT`, `##DL` equal and by offset, chained `##DL`, empty fragments, gaps between blocks, records and VLSD entries straddling blocks, `##DZ` deflate and transposed, `##HL`, mixed lists, `##LD` with and without `##DI` (also compressed), record ids of 0, 1 and 8 bytes, remote masters, empty groups, byte-less groups, missing / empty / repeated names.
- Compared, bit for bit (any NaN equal to any NaN) and by error kind: `Mdf` with `MdfIndex` built locally, through a range reader, and both after JSON; `MdfReader`; `read`, `values`, `read_many`, `time_range`, `conversion`, `channel`, `groups`, `group`, `channel_names`; raw and physical; record windows (edges, empty, past the end, `u64::MAX`), time windows (exact bounds, open, reversed, infinite). `read` always equals `values`, `read_many` equals single reads.
- Raw numbers against an independent bit-by-bit decoder: 12,000 channels, no difference, so `RecordDecoder`'s fast loop is correct.
- Cut of everything, cut to a window against a windowed read, merge of a cut in two, and column conversion return the same values, validity, units, comments, sources and conversions. Column conversion of unsorted files (300) equals that of their sorted twins.

Deliberate and not reported: cut's 1e-12 relative tolerance (a record at 1.2000000000000002 is kept for the bound 1.2, a windowed read excludes it; stated only in a code comment, worth a sentence in docs/API.md); refusal of unsorted files; remote masters with another record count (listed in `skipped_channels`); virtual channels stored by cut.

Not covered: the wasm / TypeScript fragment reads and the Python bindings; attachments; comparison with asammdf (not installed here); merges of unrelated files; big-endian files (only big-endian channels). The machine was overloaded, so the last two rows of the table are small samples.
