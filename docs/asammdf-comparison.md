# Comparison with asammdf (Python)

This section documents tested interoperability and differences between `mf4-rs` and `asammdf` 8.7.2 (the dominant open-source Python MDF library). Both libraries produce valid MDF 4.10 files that the other can read.

## Interoperability Status

- **mf4-rs files read by asammdf**: All tested scenarios work correctly, including multi-group files, data block splitting via `##DL`, and value-to-text conversions (conversion type 7)
- **asammdf files read by mf4-rs**: Works, including compressed (`##DZ`, plain and transposed) files. asammdf adds an auto-generated lowercase `time` master channel per group (in addition to any user-created `Time` channel), so mf4-rs sees one extra channel per group.
- **Value accuracy**: Both produce correct values when cross-reading. All standard integer and float data types (uint8-64, int8-64, float32, float64) round-trip correctly

## Key Structural Differences

| Aspect | mf4-rs | asammdf |
|--------|--------|---------|
| **Default float precision** | 64-bit with `add_float_channel()`; 32-bit with the generic `add_channel` (`default_bits()` returns 32 for FloatLE) | 64-bit (uses numpy float64) |
| **Master channel** | User-created channel: `add_time_channel()`, or `set_time_channel()` with the building blocks | Auto-generates a separate lowercase `time` channel per group |
| **Channel group name** | `add_channel_group(name)` writes the name as the `##CG` acquisition name (`##TX`); `set_channel_group_comment` writes the comment | Writes `comment` and `acq_name` to `##CG` metadata block |
| **File header timestamp** | Set to current time by `init_mdf_file` (override with `set_start_time`) | Sets to current time at file creation |
| **File history (`##FH`)** | One entry per write (`<TX>created</TX>`, `tool_id`/`tool_vendor` `mf4-rs`, `tool_version` = crate version); cut / merge keep the source history and add an entry | Writes `##FH` block with tool info |
| **Metadata blocks (`##MD`)** | Only the `##FH` history comment (group comments are `##TX`) | Writes XML `##MD` blocks for group comments |
| **File size** | ~2.5x smaller for equivalent data (fewer metadata blocks, 32-bit floats) | Larger due to 64-bit types, extra channels, and metadata |
| **Program ID** | `mf4-rs` | `amdf8.7.` |

## Feature Comparison

| Feature | mf4-rs | asammdf |
|---------|--------|---------|
| MDF versions | 4.1+ only | MDF 2.x, 3.x, 4.x (full spec) |
| Compression (`##DZ`) | Read (deflate + transposition; `Mdf`, `MdfIndex`, cut, merge, column conversion); writer does not compress | Full support (deflate + transposition) |
| VLSD channels | Read and write (`##SD`/`##DL` chains) | Full read/write support |
| Array channels (`##CA`) | Read: CN-template fixed-size arrays as element channels `Name[i][j]` (no writing; CG/DG templates, dynamic sizes and nested compositions unsupported) | Full read/write, arrays as n-D samples |
| MDF 4.2 `##LD`/`##DV`/`##DI` | Read (`Mdf`, `MdfIndex`, cut) and written by `to_column_oriented` for columns with invalid samples | ≥ 8.8.0: cannot parse `##LD`; ≤ 8.7.2: reads `##LD`, but `##LD`+`##DI` only for 1-byte values |
| Conversions | All 12 types implemented, chained resolution | All types, same spec coverage |
| Algebraic formulas | Operators and common functions, no comparisons or `where`; a formula that cannot be evaluated leaves the raw values unchanged; the remainder keeps the sign of the dividend (`-1 % 3` = -1) | More functions; the remainder keeps the sign of the divisor (`-1 % 3` = 2) |
| Bus logging (CAN/LIN/FlexRay) | No bus-specific support | Full bus extraction and decoding |
| Attachments | Read embedded (incl. compressed, MD5-checked) and list external ones; write embedded (`add_attachment`); kept by cut/merge/column conversion | Read/write embedded and referenced files |
| Events/triggers | Not supported | Full support |
| Signal processing | `cut_mdf_by_time()`, `merge_files()` only | Cut, resample, filter, concatenate, stack |
| Export formats | JSON index only | CSV, HDF5, Excel, Parquet, MDF3 |
| Remote file access | `ByteRangeReader` trait (HTTP/S3 pluggable) | Not supported |
| JSON index system | Yes (unique to mf4-rs) | No equivalent |
| Byte range calculation | Yes (for HTTP range requests) | No equivalent |
| Data block auto-splitting | Yes (at 4MB boundary) | Yes |
| String channels (write) | `add_string_channel` / text types via `add_channel` (variable-length), in all three languages | Via numpy byte-string arrays |

## Python API Surface

| Class | mf4-rs | asammdf |
|-------|--------|---------|
| Reader | `Mdf` - name-based contract API (`groups`, `group`, `channel`, `read`→`Signal`, `values`→numpy, `time_range`, `conversion`, `__getitem__`) | `MDF` - 58+ methods |
| Writer | `MdfWriter` - 20 contract methods | `MDF.append()` + `Signal` (numpy-based) |
| Index | `MdfIndex` - name-based, source-aware (`from_url`/`source`), lazy `read`→`Signal` / `values`→numpy, windowed reads | No equivalent |

## Performance (100K records, 4 x f64 channels)

**Rust API (native, --release):**

| Operation | Time |
|-----------|------|
| `write_record()` loop | ~0.008s |
| `write_records()` bulk | ~0.013s |
| `write_records_u64()` bulk | ~0.009s |
| Read all channels | ~0.006s |

**Python API comparison (same data):**

Measured 2026-07 with 1M records × 4 f64 channels + time (see `review/bench.py`):

| Operation | mf4-rs Python bindings | asammdf |
|-----------|------------------------|---------|
| Write bulk (`write_columns` / `append+save`) | ~0.06s | ~0.3-0.5s |
| Write record-at-a-time loop | ~1.2-1.4 µs/record | n/a |
| Read 4 channels → numpy (`values` / `.samples`) | ~0.03-0.05s | ~0.1s |
| Read 4 channels → pandas Series (`read().to_series()`, DatetimeIndex) | ~0.15-0.19s | n/a (raw seconds only) |
| Cold single-channel read (JSON index vs open+get) | ~0.007s | ~0.03s |

`read()` builds numeric signals through a numpy fast path and `to_series()` constructs the
DatetimeIndex from a Rust-computed `datetime64[ns]` array; only channels with
text/bytes values fall back to per-object conversion. `Mdf.read`/`Mdf.values`
release the GIL during decoding.

## Recommended Improvements Based on Comparison

1. **64-bit float default**: `add_float_channel()` writes 64-bit; the generic `add_channel` with `FloatLE` still defaults to 32 bits via `default_bits()`
2. **Unsorted files via index**: index-based VLSD reads are now supported (string/byte-array VLSD channels resolve through `read()` / `values()`; `byte_ranges()` still refuses them). Unsorted data groups are still refused with a clear error; implementing them would unlock CANedge-style bus logs
