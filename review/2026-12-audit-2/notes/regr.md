# Unannounced behaviour changes, v5.2.0 -> v6.0.0 (REGR)

Method: one harness source, built once against each version (`work/regr/c_old`, `c_new`; binaries `bin/old`, `bin/new`). They cannot be linked into one program: the `cdylib` crate type makes cargo write both to `libmf4_rs.rlib`, so a renamed double dependency silently links **one** version twice. (My first comparison did that and showed no differences; it was discarded.)
Inputs: every buffer up to 3 MB that v6's own Rust tests parse (2,247 files, captured by a patched copy): all 463 outside `corrupt_files`, and every fifth of the 1,784 from `corrupt_files` (357). Per file, about 150 calls per group on `Mdf` and `MdfIndex`, five cuts, merge with itself, column conversion, index save. Outputs and saved indexes were then read by both versions. Plus 11 writer scenarios.

"Announced" = CHANGELOG 6.0.0, the commit's BREAKING CHANGE footer, the first audit's report, docs/API.md.

**No regression was found on valid files**: every value difference there is v6 being right and v5.2 wrong or refusing.

## REGR-1 v5.2 wrote broken files when groups were written in turn; v6 fixes it but tells nobody
- **Severity:** high for users of existing files, documentation only (the v6 code is right) · **Effort:** S · **Evidence:** reproduced
- **Where:** fix in `src/writer/mdf_writer/data.rs` (`room_at`, `split_dt_block`), test `tests/write_paths.rs:357` `groups_can_be_written_alternately`. CHANGELOG 6.0.0, the commit footer and the first audit's report do not mention it. `docs/API.md` only says that several groups "may be open and written in turn".
- **Problem:** with two groups open, v5.2 appended both groups' records to the end of the file, while each `##DT` claimed one contiguous run. `write_record`, `write_columns` and `finalize` all returned `Ok`. Such files hold wrong values, and v6 cannot repair them on reading.
- **Reproduction** (`work/regr/w.rs`, case `interleave`: `A(t, u32)` and `B(t, string)` open, 20 alternating `write_record` calls, `t` = 0, 1, 2, ...):
```
v5.2  write OK   A.t = [6.98e-315, 0.0, 0.0, 0.0, 0.0, 5e-324, ...]   A.c0 = [344, 0, 0, 0, 1072693248, ...]
v6.0  write OK   A.t = [0.0, 1.0, 2.0, 3.0, ...]                       A.c0 = [0, 1, 2, 3, ...]
```
  Opening two groups before writing either one was enough: case `colsf64` opens both, writes only the first, and v5.2 already misplaces its records.
- **Fix:** add a "Fixes" note to the 6.0.0 changelog section and GitHub release: files written by <= 5.2.0 with more than one data block open at a time are damaged and must be written again. The versions before 5.2.0 were not run; check when it began before naming a range. CLAUDE.md forbids adding release sections by hand, so **how to publish the note is the user's decision**.
- **Cost of the fix in v6** (documented): strict alternation makes one `##DT` per record (this example: 2,334 -> 3,790 bytes).
- **Impact:** none on code or API. **Test:** exists.

## REGR-2 Cut and merge now succeed, without the scaling, on files v5.2 refused
- **Severity:** high (wrong data without an error; damaged input only) · **Effort:** S · **Evidence:** reproduced
- Same defect as **DUP2-1**; new here: for these inputs it is a regression. v5.2 failed on open, so cut and merge failed. v6 opens the file (announced only in `.claude/rules/blocks-parsing.md`), the read fails, but cut and merge drop the conversion.
- **Where:** `src/blocks/channel_group_block.rs` `read_channels_within` (parse error of a conversion ignored on open) together with `src/copy.rs` `clone_nested`.
- **Reproduction:** a file with `phys = 1 + 2x`, raw 0..4; the id of that `##CC` changed to `##XX`:
```
v5.2  open, cut, merge   ERR Invalid block identifier: Expected "##CC", got "##XX"
v6.0  open OK; read ERR (same text); cut OK, merge OK
      read of the cut:   [0, 1, 2, 3, 4], conversion None      <- true values 1, 3, 5, 7, 9
```
  In the 357 corrupt files, the full-range cut changed from refused to accepted for 9 files with a channel that v6 itself cannot read.
- `to_column_oriented` also returns `Ok` and unscaled values for this file, **in both versions** (`src/column.rs:1738`, `_ => return Ok(0)` for an unknown block id). DUP2-1's fix should cover that path too.
- **Fix:** as DUP2-1: a channel's own conversion link that does not lead to a readable `##CC` is an error in cut, merge and column conversion. Impact: back to v5.2's result for cut and merge; the file still opens. No API change.
- **Test:** the file above through all three; expect the error `Mdf::read` gives.

## REGR-3 A wrong `##CC` length now fails reads and the whole `file_layout()`
- **Severity:** low (damaged or non-conforming files) · **Effort:** S · **Evidence:** reproduced
- **Where:** `src/blocks/conversion/base.rs` (`from_bytes` now needs the block's full stated length); `src/block_layout.rs:699` passes the error on with `?`.
- **Problem:** v5.2 used only the fields it needed. v6 needs `block_len` bytes to be in the file. For reads that is a defensible result of SAFE-3, but it is not announced. For `file_layout()` it defeats the purpose: the rules call it "lenient by design", yet one bad conversion hides every other block of the file one is trying to diagnose.
- **Reproduction:** `##CC` at 1008 of a 2,724-byte file, `block_len` 96 changed to 2724, fields intact:
```
v5.2  read c0 = [1.0, 3.0, 5.0, 7.0, 9.0]     file_layout OK, 31 blocks
v6.0  read c0 ERR Buffer too small ... need at least 2724 bytes, got 1716     file_layout ERR (same)
```
  `file_layout()` went from OK to an error in 9 of the 357 corrupt files. An unreadable block id (REGR-2's file) already failed the layout in v5.2.
- **Fix:** in `walk_conversion`, on a parse error record the block from its header with the error as its description and go on. Leave reads strict; mention it in the release note.
- **Impact:** `file_layout()` succeeds on more files; no API change. **Test:** both files; the other blocks must be listed.

## REGR-4 Whole reads of large virtual-only groups are refused, and API.md does not say so
- **Severity:** low · **Effort:** S · **Evidence:** reproduced
- **Where:** `src/api/channel.rs` (`unbacked_records_error`), same rule in the index. Limit `MAX_UNBACKED_RECORDS` = 16,777,216. The first audit's "stays as it was" list gives the limit for cut and merge only; `docs/API.md` has nothing for `read` / `values`.
- **Problem:** a valid group with only virtual channels and more records than that could be read in v5.2 `Mdf`.
- **Reproduction:** see "Virtual group" output at the end of this file (20,000,000 records, no data block).
- **Fix:** one sentence in `docs/API.md` under `read` / `values` (limit, and the way round it: record windows). The error text already explains it. No behaviour change.

## REGR-5 Merge refuses a data group with several empty channel groups
- **Severity:** low · **Effort:** S · **Evidence:** reproduced
- **Where:** `src/copy.rs` `groups`. v5.2 merge refused such a data group only when it had record ids, on reading its records; cut always refused. v6 merge refuses always, also when nothing is stored.
- **Reproduction:** corpus file `index-0ebf2650a8575da9.mf4` (one `##DG`, two `##CG` without data, record id length 0): v5.2 `merge OK`, v6 `ERR Not supported: merge: data groups with multiple channel groups (unsorted files) are not supported`.
- **Fix:** let `groups` accept a data group whose `data_block_addr` is 0 and write each channel group on its own. This would also let cut accept it, which it never did. Or leave it and list it in the release note; both are defensible.
- **Test:** cut and merge of that file.

## Note for the release text
The CHANGELOG has one line for all of 6.0.0 (see DOC-5). Changes a user can notice that it does not name, all correct as far as tested:
- cut honours virtual masters and masters without a sync type (it kept all records before);
- merge accepts invalidation bits, keeps comments and flags, and joins groups one to one (v5.2 put all matching groups of the second file into the first match);
- groups whose stored record count is 0 or wrong give their real records in the index, as `Mdf` did;
- zero-width channels give one value per record instead of none;
- files with one unreadable conversion open;
- `to_column_oriented` accepts its input as output;
- error *text* changed with the kinds: Python and TypeScript callers that match "Block serialization error" no longer match.

## Checked and fine
- **Values:** on the valid files, no difference in `read`, raw `read`, `values`, `read_many`, time windows (open, inverted, NaN, infinite), record windows, `time_range`, metadata, conversions or attachments other than those listed above.
- **Index JSON, both directions:** tested on the 463 files. Every index saved by v6 loads in v5.2. Every index saved by v5.2 that v5.2 itself could load also loads in v6 and reads the same (or better, for wrong record counts and zero-width channels). v5.2 saved 20 indexes that neither version loads (record size 0 with a data block); v6 asks for the same rebuild, and its own indexes of those files load.
- **Writer bytes:** 700,000 `write_record` calls, 600,000-row `write_columns`, 6 MB of VLSD, three groups one after the other and a batch refused half-way are byte-identical apart from 7 bytes (the `##FH` time and version). `record_buf` is no longer reset for each record; every encoder overwrites its whole field, so nothing stale remains.
- **Misuse of the writer** is refused in the same places; only the error kind changed (`InvalidArgument`), as announced.
- **Crashes:** 4 of the 357 corrupt files ended v5.2 with an abort while reading (3 GB memory limit), 2 made its `file_layout` panic. v6 did neither on any file.
- **Public API:** compared by text, not with `cargo-semver-checks` (not installed). Removed `pub fn`s are the four announced ones. No public field was removed, and `IndexedAttachment` moved but is still exported from `index`. The Python stubs declare the same classes, members, arguments and types.
- **Not covered:** HTTP readers, wasm at run time, Python at run time, Windows, files over 3 MB apart from the writer cases, four fifths of the corrupt corpus.

## Virtual group (REGR-4)
```
old: mdf[0].Counter.values	OK [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 20.0, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 30.0
new: mdf[0].Counter.values	ERR Invalid argument: refusing to read 20000000 records of a virtual channel at once: the group stores no data that confirms this count. Read it in record windows of at most 1677
```
