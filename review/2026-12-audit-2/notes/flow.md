# MERGE, CUT AND REAL WORKFLOWS (FLOW), commit 43ebfe7
Scripts: `$S/work/flow/{a,b,c,d}.py` (helpers `h.py`), run with `$S/work/bind/venv/bin/python` (its `src` is identical to the repo's; asammdf 8.8.35).
File notation: `Engine{Time,Temp}` = one group written with `MdfWriter`, three records, times 0,1,2.

## FLOW-1: merge ignores that the two files start at different times; every absolute time of the second file is then wrong
- Severity **high** (wrong time without an error), effort S to document, M to fix. Reproduced.
- Where: `src/merge.rs` `merge_to_file` (`copy_start_time(&mdf1)`, records copied verbatim). The Rust doc comment of `merge_files` states it ("no re-basing"). `docs/API.md:377`, README and the Python docstring do not.
- Repro (`a.py`): `a` starts at S, `b1` starts at S + 3600 s, both `Engine{Time,Temp}`.
  ```
  merge -> Time [0,1,2,0,1,2], start S
  read("Temp").to_series()                    b1's samples dated S+0..2 s, one hour early
  cut_mdf_by_utc(merged, S+3600, S+3602)      0 records  (b1 was recorded exactly then), no error
  cut_mdf_by_utc(merged, S, S+2)              6 records, 3 of them from an hour later
  read("Temp", start_time=0, end_time=1)      error: time axis not monotonic
  asammdf MDF.concatenate([a, b1])            Time [0,1,2,3600,3601,3602]
  ```
  Groups of the second file that are appended separately are wrong in the same way, without the monotonic error as a hint.
- Fix, two steps: (1) now, no behaviour change: say so in API.md, the Python docstring and README. (2) **Maintainer decision**: re-basing. Records are copied raw, and an integer master or one with a conversion cannot always hold the shifted value, so an exact shift is simple only for float masters without conversion. Options: a new `merge` option (contract change, `feat`), or refuse / shift by default (behaviour change). Do not change the default silently: files whose master already continues (`examples/merge_files.rs`) rely on it.
- Test: the two files above; assert the documented times, and the shifted ones once an option exists.

## FLOW-2: merge joins groups that have different names, so one group's samples appear under another's
- Severity **high** (wrong attribution without an error), effort S. Reproduced. Deliberate in part: API.md says "preferring one with the same name" and `file-operations.md` "then the rest". Nothing says that the second name is lost.
- Where: `src/merge.rs` `merge_to_file`, second loop (`others`): any group with an equal layout is accepted, also one that already got its namesake.
- Repro (`a.py`): first = `Engine{Time,Temp}`; second = `Engine{Time,Temp}`, `Gearbox{Time,Temp}` (temperatures 900..902).
  ```
  merged groups: only "Engine", Temp [100,101,102, 200,201,202, 900,901,902]     "Gearbox" is gone
  first = Wheel{Time,Temp}, second = Oil{Time,Temp}:  only "Wheel", Temp [1,2,3, 500,501,502]
  ```
  Loggers commonly write many groups `{t, value}` of one layout, so a group that only the second file has is likely to be hit.
- Fix: in the second loop join only when the names are equal or at least one of the groups has no name; otherwise append the group separately. No data is lost, no API change; **behaviour change**: such outputs have more groups. Needs the maintainer's yes, as the rule file describes the present order. Minimum: document that the name is dropped.
- By reading only: the acquisition source (`##SI`, e.g. CAN 1 against CAN 2) is not compared either; two same-named groups of different buses are joined.
- Test: both cases above; unnamed groups still join.

## FLOW-3: `cut_mdf_by_utc` and `to_series` treat an angle, distance or index master as seconds
- Severity medium, effort S. Reproduced (`b.py`).
- Where: `src/cut.rs` `cut_mdf_by_utc` → `cut_mdf_by_time` → `src/copy.rs` `SourceRecords::new` (master = `cn_type` 2 or 3, any sync type); Python `Signal.to_series`.
- For `cut_mdf_by_time` this is the documented rule (the master's own unit). UTC bounds have no meaning in degrees.
- Repro: `Crank{Angle,P}`, `cn_sync_type` patched to 2, angles 0, 90, ... 720:
  ```
  cut_mdf_by_utc(S, S+100 s)    keeps angles [0, 90], drops the other 7 records, Ok
  read("P").to_series()         index 22:13:20, 22:14:50: 90 degrees shown as 90 seconds
  ```
- Fix: for a UTC cut, treat a master with `cn_sync_type` other than 1 (and 0, which old files write) as "no time master": keep the group whole, as already documented for groups without a master. `to_series`: use the plain numeric index there, as when the file has no start time; this needs the sync type in the binding. No API change; behaviour changes only for such groups.
- Also: the doc comment of `cut_mdf_by_time` says "channel type `2` and sync type `1`", which has not been true since DUP-4.
- Test: one file with a time group and an angle group; UTC cut keeps the angle group whole.

## FLOW-4: a recording that was not finalized looks like a finished file and loses all but its first 4 MB
- Severity medium, effort S/M. Reproduced (`a.py`, `b.py`).
- Where: `src/blocks/identification_block.rs:21` (the writer writes `MDF     ` from the start; `UnFinMF ` is never used), `finish_data_block` (links further blocks and writes the record count only at the end).
- Repro: `write_columns` of 20 × 100,000 records without `finish_data_block`/`finalize` (a crash, or another process reading meanwhile); 32 MB on disk:
  ```
  first bytes          b"MDF     4.10    "
  groups[0].record_count   0            read("v")   262,142 values, no error
  cut_mdf_by_time          Ok, 262,142 records     (1,737,858 are in the file but not reachable)
  ```
  The two answers also contradict each other (0 records, 262,142 values).
- MDF 4 has the id `UnFinMF ` with "unfinalized" flags for this. mf4-rs refuses such files with "Invalid file identifier: Expected ..., found UnFinMF", which is at least not silent.
- Fix: write `UnFinMF ` with the flags for record counts and block lists, and set `MDF     ` in `finalize`. The readers then refuse. **Maintainer decision:** today the first 4 MB of a crashed recording can still be read, and so can a file whose user forgot `finalize`. A softer step: document it at `finalize` in API.md; and improve the refusal's text ("the file was not finalized by its recorder").
- Test: drop a writer before `finalize`, assert the id and the error; the finalized bytes are unchanged.

## FLOW-5: cut and merge drop the header's start angle and start distance
- Severity low, effort S. Reproduced (`b.py`).
- Where: `src/copy.rs` `copy_start_time` copies five time fields only, not `flags`, `start_angle`, `start_distance` (`header_block.rs:24`).
- Repro: input `hd_flags` 3, 1.5 rad, 2000 m → cut `0, 0, 0`; merge `0, 0, 0`; column conversion `3, 1.5, 2000`. Angle and distance masters are relative to these values.
- Fix: write the three fields too (merge: the first file's). Do it together with PAR-2 (header comment). No API change. Test: compare the header bytes 150 and 152..168.

## FLOW-6: `cut_mdf_by_time` accepts NaN bounds and writes an empty file
- Severity low, effort S. Reproduced (`a.py`).
- `cut_mdf_by_time(in, out, nan, 1.0)` → Ok, 0 records; with `out == in` this empties the recording. `read(start_time=nan)` fails with "start_time must not be NaN".
- Fix: the same check and message at the start of `cut_mdf_by_time`, before the output is touched. Behaviour change: error instead of an empty output. Test: both bounds; the output file is unchanged.

## FLOW-7: merging three files one after another leaves the third apart when a channel is virtual
- Severity low, effort S to document. Reproduced (`c.py`). Known in the rule file, not in `docs/API.md`.
- `merge(merge(a,a),a)` with a virtual channel `v`: two groups named `E` with 6 and 3 records; `read("v")` returns 6 of the 9 values.
- Fix: one sentence in API.md. (Joining would mean continuing the stored index; not worth it.)

## FLOW-8: an index reads a same-sized replacement file without noticing
- Severity low, effort S to document. Reproduced (`a.py`). API.md promises only the size check, so this is a gap in the promise, not a broken one.
- Index of `E{Time,Temp}`; the file is replaced (rename) by an equally large `E{Time,Load}` → `read("Temp")` returns Load's values. Recorders with fixed channels and lengths do produce equal sizes.
- Fix: say in API.md that only the size is checked. Comparing the header's start time as well would cost one 72-byte read (one extra request over HTTP) per attached source; optional.

## Checked and fine
- asammdf files merged: plain + deflate, two groups, invalidation bits, fixed-length text; then cut across the seam, column conversion, index: values and validity equal everywhere, asammdf reads merge and cut output equally (invalidation bits ignored there).
- Different channel order: groups stay apart, values right. The same file twice, three times, and in place (`output == first`); a chain of 8 merges with continuing time, and a time window over a seam.
- Cut: integer raw master with conversion 0.1 (bounds 0.3 and 0.7 both kept), cutting the cut again changes nothing, window outside the file, start > end and infinite bounds behave like `read`; time window on an angle master equals `read`.
- Column conversion of its own output, twice: same values; the file grows by 336 bytes each time (one history entry). Cut and merge refuse column-oriented files with a clear error (API.md does not mention that limit; worth half a sentence).
- `UnFinMF ` files are refused, not misread.
- Paths: non-ASCII directories, a 254-byte file name, in-place cut and conversion there. `save` / `load` / `set_source`: no source, moved file, wrong file each give a clear error; the new path works.
- 20,000 channels: merge 0.09 s, cut 0.07 s, column conversion 0.18 s, index of the result 0.08 s.
- Two `MdfWriter`s on one path: the one finalized last won in a small interleaved run and the file was readable. No protection exists; not counted as a finding.
- Not covered: units kept only in the conversion block (neither mf4-rs nor asammdf shows them), attachments (only read; covered by the first audit and ROB-3), merging files with different "local time" flags, a file truncated while mapped (documented).
