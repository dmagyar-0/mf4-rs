# TEST QUALITY findings (area TEST)

## Method
Scratch copy (`$S/mut`), sources identical to the repo. 53 hand-picked mutants (`$S/mutants.py`), one at a time (`$S/runmut.py`),
`cargo test --features http --lib --tests`, with all tests/*.rs linked as one binary (vlsd_memory separate). Not run: Python and JS suites
(they need rebuilt bindings), so "survives" means "survives the Rust suite".
From mutant 09 on, the slow resource-limit tests were skipped in the first pass; survivors 09 12 21 31 32 34 38 39 40 (and 22) were rerun
with them. The other survivors (14-17 19 24-26 29 30 35 37 42) were not, but no skipped test looks at what they change.

Result: 30 detected (01, 10 and 22 only by a hang), 23 survived. Of the 23:
- 15 real gaps, each PROVEN: a new test passes on the original and fails on exactly its mutant (`$S/killrun.py`, output in TEST-1..8)
- 1 real gap by reading (21, TEST-9)
- 3 equivalent: 03 (pairing already checked in storage), 12 (`<` vs `<=` after the 1e-12 tolerance), 32 (pieces are contiguous by construction)
- 4 judged harmless by reading, not proven: 34 (a later slice check reports the same corrupt entry), 38 and 39 (header check at read time
  rejects the derived size), 40 (block limit exceeded by up to 24 bytes)

The new tests are ready to clean up and move: `$S/findings/tests_missing/killers.rs` (k1..k10); k11 and k12 are inline below.
All fixes are test-only: no behaviour or API impact. No product bug was found by them: all 12 pass on the current code.

## TEST-1 merge: nothing checks that groups with different conversions or invalidation bits stay apart
Severity medium (a regression = silent wrong values), effort S, reproduced. src/merge.rs `Fingerprints::of`, `candidates`.
Mutants: 25 (conversion values left out of the fingerprint), 24 (`pos_invalidation_bit` ignored).
Missing tests: k4 = merge two files equal but for linear factor 2 / 3, expect 2 groups, last values 6.0 / 9.0.
k3 = same with invalidation bit 0 / 3, expect 2 groups, each with only sample 1 invalid.

## TEST-2 column: time axes that differ only in invalid samples
Severity medium, S, reproduced. src/column.rs `prescan` (mutant 29: the validity bit is not hashed). A regression shares one axis for both groups.
Missing test: k6 = two groups, same times, master invalid at record 1 / 2; expect time_groups 2, shared_time_groups 0.

## TEST-3 column: unpaired ##DV / ##DI is never tried on the converter
Severity medium, S, reproduced. src/column.rs (`paired`, mutant 26). tests/list_data.rs tests this for Mdf and MdfIndex only.
Missing test (k11, in tests/list_data.rs): `assert!(to_column_oriented_bytes(&build(Lists::BadDi, true), &Default::default()).is_err())`.

## TEST-4 cut/merge copy: conversion links, group flags, path separator, value range
Severity medium, S, reproduced. src/copy.rs. Mutants 16 (cc_inverse dropped), 17 (cc unit link replaced by the comment), 14 (CG flags 0b110 dropped),
15 (path separator dropped), 19 (max of joined value ranges); src/column.rs mutant 30 (path separator).
tests/cut_metadata_blocks.rs builds a ##CC with all four links None and compares block counts with `>=`, so it cannot see this.
Missing tests: k1, k1b, k1c, k2 (compare the texts behind name/unit/comment and the inverse's cc_val), k5 (ranges 0..3 and 5..8 give 0..8).

## TEST-5 virtual master group with fewer cycles than its users
Severity medium, S, reproduced. src/parsing/raw_data_group.rs `records` (09), src/column.rs `count_unstored_records` (31): `cycles.min(...)` can go.
Missing tests: k9 = column file of a virtual master, its cycle count patched 10 -> 3; Mdf and MdfIndex both read 3 values.
k10 = reconvert it; expect "remote master dropped (10 records, master group has 3)".

## TEST-6 index: VLSD window ending in an empty entry at the end of the stream
Severity medium, S, reproduced. src/index/decode.rs `filter(|&e| e <= stream_len)` (35). With `<`, a valid file fails to read.
Missing test: k7 = strings "a","bb",""; index read of records(1,2) equals Mdf.

## TEST-7 byte_ranges: block ending exactly before the field
Severity low, S, reproduced. src/index/byte_ranges.rs `checked_sub(field_offset + 1)` (37); a regression returns bytes past the last field.
Missing test (k12, in tests/index_split_records.rs): `split_data_block(&path, &[1016, 46_984], None)`, then `byte_ranges("Val")` ==
`[(s0+8, 41*24+8), (s1, 46_984-8)]`.

## TEST-8 writer: ##DL equal-length flag when the last block is longer
Severity low, S, reproduced. src/writer/mdf_writer/data.rs `&& *last <= lengths[0]` (42). Our readers use the block headers, so only a
structural test (or another tool) notices the wrong ##DL.
Missing test: k8 = two groups written alternately (1 record, other group, 5 records); ##DL flag bit 0 is 0, offsets are [0, 8].

## TEST-9 copy: guard against overlapping VLSD entries
Severity low, S-M, read (mutant 21 survives, no test written). src/copy.rs `EntryCopier::copy` "entries ... overlap".
Missing test: ##SD whose entries at offsets 0,1,2,... overlap; cut must fail with that error.

## TEST-10 fuzz/ is not run anywhere
Severity low, S, checked. No workflow, rule file or doc names it (grep of .github, .claude, CLAUDE.md, README.md, docs). It still compiles
(`cargo check` in the copy). It covers no write path but the column converter: cut and merge are missing. The deterministic
`random_mutations_never_panic` (fixed seed, 1500 rounds) is the only automatic substitute.
Fix: `cargo check` of fuzz/ on PRs so it cannot rot; optionally a short scheduled run; add cut and merge to the target.

## TEST-11 wall-clock assertions
Severity low, S, read. tests/cloud_index.rs:280 (< 2 s) and :458 (< 5 s). The request-count assertions next to them already check the point.
They did not fail here at load 10-18, so this is a risk, not an observed flake. Fix: drop the two time assertions.

## TEST-12 fixed file names in the shared temp dir
Severity low, S, read. About 50 tests use `temp_dir().join("fixed.mf4")` (api, index, merge, cut_*, index_window, enhanced_index_conversions...).
Names do not clash inside one run, but two checkouts tested at once on one machine overwrite each other's files (I set TMPDIR per copy
to avoid it; the clash itself was not reproduced). Fix: `tempfile::tempdir()`, already a dev-dependency.

## TEST-13 assertions that check too little
Severity low, S, read.
- tests/index.rs `test_multiple_channels_same_name` (~449): writes 25.0 and 30.0 but only counts the groups. Compare the two values read by group position.
- tests/index.rs `test_byte_ranges` (236): only "not empty", "> 0", "<=". For 5 records of 6 bytes it can assert the exact range; or delete it,
  since `index_byte_ranges_cover_split_records` is exact.
- tests/cut_metadata_blocks.rs: `>=` block counts (see TEST-4).

## Checked and fine
Detected: record straddling, bit order of non-aligned BE integers, sign extension, invalidation bit position, all-invalid flag, window end bound,
cut tolerance, source path link, attachment links, VLSD last entry, narrow offsets in merge, remote master count, time key unit,
index header length check, byte range start, integer range check, block split between groups, ##DZ tail and length, range upper bound,
nearest-key tie, HTTP known size, parallel result order and first-error order, repeated data blocks.
No `#[ignore]` tests. Random tests use fixed seeds. No order-dependent test seen: the suite passed with all files in one process.
Cyclic-chain tests do detect a lost check, but by endless allocation: run mutants under `ulimit -v`.
