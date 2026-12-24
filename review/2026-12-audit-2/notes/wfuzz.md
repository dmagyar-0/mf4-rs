# WRITER MODEL FUZZ (WFZ), commit 43ebfe7

Program: `work/wfuzz/src/main.rs` (random call sequences against a model), `work/wfuzz/src/bin/p.rs` (two directed probes).
Final run: 8,094 files, about 5 million calls, 60 s, release build with overflow checks: **no mismatch**. The two findings come from an earlier run whose mmap files were too small, and from the directed probes.

## WFZ-1: after a failed write, `write_records` and `write_raw_record` count records that are not in the file; the finished file cannot be read
- Severity medium, effort S, reproduced with `new_mmap` (full mapping). For the default file backend (full disk) by reading only.
- Where: `src/writer/mdf_writer/data.rs` `write_batch` (`dt.record_count += 1` while buffering, the write comes later) and `write_raw_records` (`dt.record_count += count` before `write_bytes`). `write_one` and `write_columns` count after the write and are right.
- Not WRI-9: that one is the split path, and its values stay readable. Here every read of the group fails, including the records written before the error.
- Repro (`p.rs`, "full how=N"): `new_mmap(path, 4096)`, one f64 channel, 5 × `write_record`, then 1,000 records until the mapping is full, then `finish_data_block`, `finalize`:
```
write_records     Err(mmap overflow)  finish Ok  finalize Ok  -> record_count 1005, values(): TooShortBuffer (actual 3312, expected 8064)
write_raw_record  Err(mmap overflow)  finish Ok  finalize Ok  -> record_count 412,  values(): TooShortBuffer (actual 3312, expected 3320)
write_columns     Err(mmap overflow)  finish Ok  finalize Ok  -> record_count 5,    values(): 5 values   (right)
```
- Fix: `write_raw_records`: add `count` after `write_bytes` succeeded. `write_batch`: keep a local count of buffered records and add it to `dt.record_count` after each successful `write_bytes` (at the split and at the end). Do it together with WRI-9.
- Impact: none on success, same bytes. After an I/O error the records written before it stay readable. No API change.
- Test: the three cases above; the readable count must equal the accepted records.

## WFZ-2: writer methods accept an id of the wrong kind and patch the wrong block
- Severity low, effort S, reproduced.
- Where: `init.rs` `write_linear_conversion`, `write_value_to_text_conversion`, `set_time_channel`, `set_channel_group_name`, `set_channel_group_comment`: they only look the id up in `block_positions`, which holds every block. `add_channel` and `start_data_block` check it properly.
- Repro (`p.rs`): all return Ok.
```
set_channel_group_name(channel_id, "X")   channel "v" is renamed: channels ["t","X"], read("v") -> ChannelNotFound; the group keeps its name
add_linear_conversion(group_id, 1, 2)     no channel has a conversion; the ##CC is linked at ##CG+56 (first sample reduction)
add_value_to_text_conversion(group_id, …) the same
set_time_channel(group_id)                writes 2 and 1 into the ##CG flags (offset 88)
set_channel_group_comment(channel_id, …)  comment is lost: written into a link of the ##CN at +64 (signal data)
```
  Mdf and MdfIndex read the values correctly in all but the first case. The offsets are by reading the block layouts, the effects on names and conversions were run.
- Fix: look channel ids up in `channel_map` and group ids in `cg_channels`, and refuse others with `InvalidArgument("unknown channel '…'" / "unknown channel group '…'")`. Same checks as API-7, so one change. Before doing so, check that groups made by `add_channel_group_with_dg` are registered: `cg_channels` gets them only from the first channel on.
- Impact: a wrong call that damaged the file becomes an error. No signature change.
- Test: each call with the wrong kind of id fails and the file reads as if it was not made.

## Checked and fine (compared with the model, in `Mdf` and `MdfIndex`, converted and raw)
- Up to 100 random steps per file over several groups in interleaved order: groups named or not, renamed, commented before, during and after their data; attachments, start time.
- All `add_*_channel` methods, all text encodings, VLSD bytes, integers of 1 to 64 bits, f32/f64, fixed byte arrays, gaps from an explicit `byte_offset`, units and comments, time channel at any position and type (int, f32, f64).
- Linear and value-to-text conversions, replaced, repeated keys, empty texts, on every channel type, added after a group is finished.
- `write_record`, `write_records`, `write_record(s)_u64`, `write_records_f64`, `write_columns` (also over the 4 MB split), raw records with invalidation bits, record id lengths 0/1/2/4/8.
- Refused without a trace: wrong count or type, out of range, non-Latin-1 text, a bad row in `write_records` (earlier rows are kept, as intended), bad or uneven columns, wrong raw size, typed writes on a raw block, double start, double finish, writes to a closed group, conversions and attachments while a block is open, big-endian channels.
- Backends: default, buffers of 1 to 5,000 bytes, `new_mmap`.
- Not covered: known issues (skipped as asked), `add_channel_group_with_dg`, the signal-data building blocks, bit offsets, time windows, `from_bytes` and saved indexes, bindings, asammdf.
